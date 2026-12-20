# JS Runtime Part 3c-2: Listeners on Loopback Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Server code of a package defines a listener with `listeners.define('<package>.<name>', { port, onConnect?, onFrame, maxLine?, maxFrame?, idleMs?, closeReply? })`. The operator binds it on a loopback address (`listeners.bind`, flag `--listen`). Rust accepts each TCP connection, applies the caps and the throttle, splits the bytes into frames (a line, a count of bytes, or the lines up to a terminator line), and runs one listener call on a shared thread for each frame, one call at a time for each connection. Rust keeps the connection state (JSON, at most 64 KiB) and the identity (`ctx.authenticate`) between calls. `ctx.write` sends bytes with back-pressure. A swap closes the connections of the old code; the stop closes all.

**Architecture:** This part extends the crate `crates/ferrobase-listen` that mail-1a makes (ruling 1). mail-1a gives the accept loops over `Accept`, the caps (`ConnCap` through `ListenLimits`), `ConnThrottle` and throttle class L (`LimitClass::L`, `AuthConnThrottle` of the binary), the `Conn` object, the `Handler` trait, `ListenerCounts`, the stop with grace, and the binds of `listeners.bind` (`BindPlan`, `bind_std`). 3c-2 adds two modules: `framer` (a pure function over bytes) and `framed` (a `Handler` that runs the frames of one connection: the byte budget `listeners.bufferMb`, the output buffer, the idle and frame limits on a `Clock`, the close reply, the swap and stop kinds, `FramedCounts`, and the trait `ListenerCalls` that the binary implements). `ferrobase-js` gets `RegistrationKind::Listener` (the definition in the fields of the registration record), the load checks (`listener_definition`, the grant check `capability_missing`), `Class::Listener` with its places, `TopTarget::Listener`/`CallTarget::Listener`, `Pool::listener_call`, the JS context of a listener call, the result check, and the side requests `listener.write` and `listener.authenticate`. The binary gets the settings, the binds of JS listener names next to the Rust ones (the `/plain` form only), a `Listener` of mail-1a in `Plain` mode for each bound JS listener with the framed handler, the `ListenerCalls` implementation over `Live` (a hold on the generation of the accept, the authenticator, the recheck), the swap and stop rules, and the auto-binds of `dev` and `test-server`. The client gets the types of `listeners` and `server.listeners` in `@ferrobase/client/testing`. The example app gets the `hello` listener with a vitest test.

**Tech Stack:** Rust (edition 2024, toolchain 1.100.1), tokio, rquickjs (through `ferrobase-js`), TypeScript (`client/`), vitest, `node:net`. No new crate (the crate `ferrobase-listen` comes from mail-1a) and no new dependency of crates.io.

**Spec:** `docs/specs/2026-12-14-js-3c-registries-listeners-design.md` (approved 2026-12-14; 3c-2 deferred then, now planned): sections 3 (terms), 4 (row 3c-2), 5 (the answer: Rust-held state), 7 (the JS API), 8 (all), 10 (the listener codes), 11 (test rules), 12 (the five changes of the master spec), 13 (rulings 6-21, 25-31), 14 (items 2-10), 15 (risks), 16 (crates). Also `docs/specs/2026-12-14-packages-4-design.md`: line 199 (a listener name is `<package>.<name>`), line 425, line 606 (capability `listen`), line 890 (`^[a-z][a-z0-9-]{0,31}$`), line 909 (the built bind key), lines 1034-1035 (3c-2 must call `check_listeners`).

## Rulings of this plan

Format: `Ruling: <what> — <why> — <cost if wrong>`.

1. Ruling: this part runs after mail-1a merges, and it uses the crate `ferrobase-listen` of mail-1a (`/Users/nas/code/ferrobase-mail/docs/plans/2026-12-17-mail-1a.md`, Tasks 1, 4, 5, 7, 8); it does not make the crate, the accept loop, the caps or throttle class L: Tasks 1-3 extend that crate. The worktree is `/Users/nas/code/ferrobase-3c2` on the branch `js-3c2-listeners`, made from `origin/main` after the merge of mail-1a; the implementer reads mail-1a's built code again first and writes each difference from facts M1-M8 below the fact — the controller's ruling of 2026-12-18 (two plans made the same crate) — 3c-2 cannot start until mail-1a is merged.
2. Ruling: the name of a JS listener is `<package>.<name>`, given whole to `listeners.define`, as `rpc.define` and `channels.define` take theirs; the package part must be the package of the calling module, else `listener_definition`; the short part matches `^[a-z][a-z0-9-]{0,31}$` (packages-4 line 890). Spec section 8's short `<name>` (in `define`, in the ready map, in `server.listeners.<name>`) becomes the full name everywhere — packages-4 line 199 and line 425 came after the 3c spec and the built bind key already uses the full name (`crates/ferrobase/src/listener_settings.rs:24-26`) — a doc text change if the owner prefers the short form in `define`.
3. Ruling: a JS listener name takes only the form `<package>.<name>=<loopback address>:<port>/plain` of mail-1a's `listener_settings` (fact M6); the forms with TLS (the short form, an address with no `/plain`) stay `listener_needs_tls` for a JS name until 3c-3, as mail-1a ruling 21 says and its test holds — spec 8.2 last bullet ("In 3c-2 only the form with `/plain` on a loopback address exists") — none.
4. Ruling: `listeners.bind` gets the flag `--listen` (repeat) on `serve`, `dev` and `test-server`, and each new key of spec 8.10 gets a flag — spec 8.10 ("Each setting is a key of 1e-1 and a flag of serve, dev and test-server"); 4b built the key with no flag (fact L4) — none.
5. Ruling: in `dev` and `test-server`, each JS listener of the bundle that no `listeners.bind` value names is bound on `127.0.0.1` with port 0, plain; a value that names it wins. Rust listeners keep the 4b rule (bound only when configured) — spec 8.13 for JS listeners; packages-4 line 909 for the Rust ones, which a test of 4b holds (`crates/ferrobase/tests/rust_listeners.rs`) — two rules for two kinds; one later ruling can make them one.
6. Ruling: `dev --listen <name>=<port>` of spec 8.13 is not added; `dev` takes the same `--listen` value form as `serve` (`<package>.<name>=127.0.0.1:<port>/plain`) — one value syntax for the operator (spec ruling 19) — a developer types a longer value.
7. Ruling: the JS listener names are known only after the pool loads the bundle; `check_binds` keeps its place for the Rust names (before the database opens, `lib.rs:1603`), and a second check for the JS names runs after the first pool start and before the bind (`lib.rs:1855`): a value with a name that neither kind declares is `listener_unknown` there. `listener_settings::declared` gets the defined names of the current generation as an argument — spec 8.2 (all checks before the ready line) — a bad JS name is found a little later in the start (after the build), still before the ready line.
8. Ruling: at each load (the first and each swap), `Registrations::check_with` gets the bundle's `PackageGrants` and calls `check_listeners(package, short names)` for each package that defines listeners; an ungranted name refuses the bundle with `LoadError::Registration { code: "capability_missing", … }` — packages-4 lines 1034-1035 — none.
9. Ruling: a bad definition is `LoadError::Registration { code: "listener_definition", message: "<name>: <option> …" }`; the count bound is 16 listeners for each package (spec: "16 in a bundle", written when a bundle was one package) — the `Registration` variant already carries a code (fact T3); spec 8.10 constants — an app with more than 16 listeners in one package is refused.
10. Ruling: the definition crosses to Rust in the fields of the registration record: `name` (full name), `payload` (the JSON text of the options: `port`, `maxLine`, `maxFrame`, `idleMs`, `closeReply`, and `hasConnect`), `function` (the index of the handler pair); the table hash covers it with no new code — the model of 3c-1 (spec 17 item 2) — none.
11. Ruling: places: listener calls hold at most `listeners.calls` (default a quarter of the places); route, registry and listener calls together hold at most `route_calls` (half), so `after` runs keep the other half — spec 8.5 and 3b ruling 12, with the registry share of 3c-1 (spec 17 item 5) — `listener_busy` comes earlier when routes and registries are busy.
12. Ruling: the new modules of `ferrobase-listen` use `Clock`, `SystemClock` and `TestClock` of `ferrobase-data` (a direct dependency, added when mail-1a's crate reaches it only through `ferrobase-tls`); the caps, the per-address key and class L are mail-1a's (`ConnCap`, `ListenLimits`, `ConnThrottle`; facts M2, M3) — one clock trait and one cap code in the server; no QuickJS in the crate's tests (spec ruling 27) — none.
13. Ruling: `ListenerCalls` is the bridge: `connect(&ConnInfo) -> Option<Box<dyn ListenerConnection>>` (the binary takes a hold on the current generation, or returns `None` for a listener that the generation does not define), then `ListenerConnection::{on_connect, on_frame}` (each returns a future of `CallEnd`), with a `Writer` handle that the crate gives for the output buffer — the binary owns the pool, the authenticator and the recheck; the crate owns sockets and bytes — one more trait object.
14. Ruling: `ctx.authenticate` is a side request `listener.authenticate` that the binary answers through the `Authenticator` of the pool's `side_context` (with `spawn_blocking`); on success the identity (`User`, scopes, `Recheck` over a `TokenCheck` of the token) is kept in the connection's `ConnIdentity` slot in Rust, never in the state; a failure counts one in throttle class T for the peer's key and throws `invalid_token` — spec 8.8, ruling 15 — the token text stays in memory (`Zeroizing`) for the life of the connection, as the socket token of 2d-1 ruling 4.
15. Ruling: before each listener call the binary runs the recheck of the kept identity; `CallerGone` drops it (the call starts with `ctx.user` null and a `debug` line `session_ended`); before each write, `begin` and commit, the primitives run the same `Recheck` (`fresh_caller`, fact K10) — spec 8.8 — none.
16. Ruling: `listener.write` is a side request whose connection comes from the call (`SideContext` gets `listener: Option<Arc<ListenerSlot>>`); the JS half splits a write over 1 MiB into 64 KiB pieces (`CHUNK_BYTES`), and the answer comes when the bytes are in the output buffer; a write in the writer scope is `unavailable_here` (`refused_in_transaction`) — spec 8.7, ruling 14, 3b ruling 34 — none.
17. Ruling: the time limits of a connection (`idleMs`, `listeners.frameMs`) run on the `Clock` that the binary gives: `SystemClock` in `serve` and `dev`, the shifted clock of the harness in `test-server`; the call limit stays on the real timer — spec 8.13, ruling 30 — none.
18. Ruling: the new log fields `listener`, `connection` and `call` are added to `SENTRY_TEXT_FIELDS` (`crates/ferrobase-log/src/sentry.rs:21`); the peer address is a field of `debug` lines only and is not added — spec 8.12 (an `error` of a listener call goes to Sentry with the call site; the id of the connection is not secret) — none.
19. Ruling: each bind of a JS name goes through mail-1a's `bind_std` (non-blocking, `SO_REUSEADDR`, `IPV6_V6ONLY` for IPv6, backlog 1024; fact M6), as the Rust names do — spec 8.2 ("as the TLS listener does") — none.
20. Ruling: spec item 14.3 (the cost of a runtime for each frame) is measured in Task 9 on the Linux machine with the example app; when the median of one frame is more than 2 ms, the default of `serverCode.sharedIdleRuntimes` (0) becomes 1 when the bundle defines at least one listener (a rule in `ServerCodeSettings::pool`, overridden by a given value) — spec 14.3 recommendation — an idle runtime holds memory on each shared thread.
21. Ruling: the five changes of the master spec (spec section 12) are made in Task 9 — spec 14.10 ("make them when the plan of 3c-2 is approved") — none.
22. ~~Ruling: a JS listener is a mail-1a `Listener` in `TlsMode::Plain` with no `MailTls`, made by `Listener::serve(sockets, Plain, None, limits, throttle, handler, stop)`: `limits` is `ListenLimits { max_open: listeners.maxConnections, max_per_peer: listeners.maxConnectionsPerAddress, pending_handshakes: 1, handshake: 10 s }` (no handshake runs in `Plain`), `throttle` is the binary's `AuthConnThrottle` (class L, mail-1a Task 8), and `handler` is the framed handler of Task 3; refusals of the caps and of class L are mail-1a's (no byte, its counts) — spec 8.3 and 8.11 name the same caps and class — the order and the counts of a refusal are mail-1a's (caps first, then class L; its ruling 9).~~ **Built as:** one mail-1a `Listener` in `TlsMode::Plain` with no `MailTls` for all the bound JS names, not one for each name, made by `Listener::serve(sockets, Plain, None, limits, throttle, handler, stop)`. `limits` is `ListenLimits { max_open: listeners.maxConnections, max_per_peer: listeners.maxConnectionsPerAddress, pending_handshakes: 1, handshake: 10 s, grace: DEFAULT_GRACE }` (the merged struct has the fifth field `grace`, 5 s, so a JS stop waits up to 5 s). The two caps are one shared cap for all JS listeners together, as spec 8.10 says ("open connections of all listeners"); one `Listener` for each name would have given a cap for each name. The handler finds the name from `conn.local()`. `throttle` is the binary's `AuthConnThrottle` (class L) and `handler` is the framed handler of Task 3. The refusals of the caps and of class L are mail-1a's (no byte, its counts, caps first, then class L; its ruling 9). `ListenerCounts` is for all JS names together, and the closes of one name come from `FramedCounts` (spec section 18, items 22 and 24).
23. Ruling: the idle limit (`idleMs`) and the frame limit (`listeners.frameMs`) run in the framed handler on the `Clock` (ruling 17); the handler does not set `Conn::read_idle` (mail-1a's idle limit runs on the tokio timer) — the harness clock of `test-server` must move them (spec 8.13) — none.
24. Ruling: the close reasons that are only of framed connections (`Close`, `Idle`, `FrameSlow`, `FrameTooLarge`, `Swap`, `CallFailed`, `SessionEnded`, `Busy`, `NotDefined`) are counted in `FramedCounts` of the handler; the accept refusals and `closed_stop` stay in mail-1a's `ListenerCounts`; the ready line and the tests read both — mail-1a's `ListenerCounts` is a fixed struct of its own reasons — two count values for one listener.

### Owner questions

None open. Rulings 2, 5 and 6 change the text of spec section 8 to match what 4b built; the owner can veto them.

## Global Constraints

- Work in `/Users/nas/code/ferrobase-3c2` on the branch `js-3c2-listeners` (ruling 1). Use absolute paths. Never write in `/Users/nas/code/tinycld`, `/Users/nas/code/ferrobase` or another worktree. Start no container.
- Edit files only with the Edit and Write tools, or `cargo fmt` (no `sed -i`, no `perl`, no `python`, no shell redirection into a file).
- Each Cargo command has the environment of the project: `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo …`. Do not set `RUSTFLAGS`. No task uses the network.
- **Test first, with the red on an assertion.** A new name first gets a body that gives a wrong answer, the assertion fails, then the code is written. `todo!()` is not permitted. **Each refusal path and each limit is mutation-checked:** the implementer removes it, runs its test, sees it fail on the assertion, and puts it back (the commit body names each one).
- **Test rules (spec section 11).** No test sleeps. No test polls with a deadline. No test asserts an upper bound on elapsed time. The one permitted time bound is `HANG_GUARD` (60 s, on a failure path only). A test waits on an event: an answer, a byte that the peer reads, a log line, a count of `ListenerCounts`, a watch, a gate, a process exit. A time limit is tested with a limit of zero (the cut) and a twin of one hour (no cut), or on `TestClock` / the shifted clock. A test that proves that a byte did NOT come sends a later probe and reads its answer first. Each server binds `127.0.0.1:0`. No random test input. No test sets an env variable of its own process. Temp directories are `tempfile::tempdir()` with mode 0700 set by the test.
- A check that passes because a step did not run is a failed check. A test that reads a list asserts that it is not empty. A test of "X is refused" has a twin that sees X pass.
- A failing check is fixed at its root cause. Never a second run, a larger time bound, a serial run or a skip. Do not ask if a failure is older than the task.
- No `unwrap()`, no `expect()`, no `unreachable!()` and no `#[allow]` on a production path. No `unsafe` (`ferrobase-listen` inherits `unsafe_code = "forbid"`). Each public item has a doc comment. A lock that can be poisoned is taken with `unwrap_or_else(PoisonError::into_inner)`.
- **SQL text is never built from a variable, also in tests.**
- **No new process-wide state.** The connection table, the byte budget, the counts and the listener service are fields of values that one start of `serve` owns.
- **No log line holds a frame byte, an output byte, the connection state or a token** (spec 8.12, 8.14). The peer address is in `debug` lines only.
- **Partial stages compile.** Each task ends with the workspace building and every test target compiling; a name that a later task fills has a body that refuses, never a `todo!()`.
- **Known-breakable files.** Each task names, in its step "Run", the existing test files that its change can turn red, and fixes each.
- **The last commands of each task, and each must pass:** `cargo test` for the crates and test targets that the task touched; `CARGO_HOME=$HOME/code/vendor/cargo cargo fmt --all --check`; `CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --all-targets`; `CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --lib --bins -- -D warnings`; `cargo clippy --workspace --all-targets --features ferrobase/test-support,ferrobase-auth/test-support,ferrobase-backup/test-support,ferrobase-build/test-support,ferrobase-config/test-support,ferrobase-data/test-support,ferrobase-js/test-support,ferrobase-listen/test-support,ferrobase-log/test-support,ferrobase-mail/test-support,ferrobase-packages/test-support,ferrobase-push/test-support,ferrobase-react-compiler/test-support,ferrobase-s3/test-support,ferrobase-sync/test-support,ferrobase-tls/test-support -- -D warnings` (`ferrobase-listen/test-support` is in the list from mail-1a on, fact M5); `CARGO_BUILD_WARNINGS=deny cargo test --workspace --no-run`. A task that changes `client/` also runs `pnpm --dir client exec tsc --noEmit` and the vitest files that it names.
- **Full suites only at the end of the plan** (Task 9), run by the controller on the Linux machine.
- Documents, comments, messages and commit messages use ASD-STE100 Simplified Technical English. A commit message names no AI tool. One commit for each task at least. Do not push. An implementer dispatches no subagent and deletes each scratch directory that it makes.
- **Security review.** A task marked **[Security]** is reviewed on the strongest model after the task and before the next task starts. The implementer lists in the commit body each check that keeps a peer inside its rights, with the test that holds it.

## Review Focus

1. **A peer that sends a terminator text inside a longer line, a CR in the middle of a line, or a frame split into one-byte reads.** The frame is the same as with one read; the terminator inside a longer line does not end an `until` frame. [Task 1: F1-F8]
2. **A connection state that holds `{ user: "<other id>" }`, and a token revoked between two frames.** `ctx.user` stays null; after the revoke the next call has `ctx.user` null and `ctx.db` throws `unavailable_here`. [Task 5: D5, D6]
3. **A peer that reads nothing while the call writes 1 MiB.** `write` waits when the 256 KiB buffer is full; the call limit (zero in the test) ends the call; the connection closes after the close reply attempt; the byte budget goes back to its full value. [Task 3: B1, B2; Task 5: D11]
4. **A swap while one connection is idle and one has a call held by a gate.** The idle one gets the close reply at once; the busy one closes when the gate opens; a new connection runs the new code; a listener that the new bundle drops closes new connections with no byte. [Task 7: W1-W3]
5. **A bundle that defines a listener that its package has no `listen` grant for, and a bind of a JS name with a typo.** The load is refused with `capability_missing`; the start stops with `listener_unknown` and the key. [Task 4: R4; Task 7: N1]
6. **Connections over `maxConnections`, over `maxConnectionsPerAddress`, and over class L on a JS listener.** Each is closed with no byte by mail-1a's layer before the framed handler or the pool sees it; the counts say why; a connection of another address still opens. [Task 6: N8; the layer's own tests: mail-1a Task 4 P2, P3]

## File Map

| Task | Creates | Modifies |
|---|---|---|
| 1 | `crates/ferrobase-listen/src/framer.rs` | `crates/ferrobase-listen/src/lib.rs` (the module) |
| 2 | `crates/ferrobase-listen/src/framed/{mod.rs,calls.rs,counts.rs}`, `crates/ferrobase-listen/tests/framed_connect.rs` | `crates/ferrobase-listen/{Cargo.toml (ferrobase-data, when ruling 12 needs it),src/lib.rs}` |
| 3 | `crates/ferrobase-listen/src/framed/{connection.rs,output.rs,budget.rs}`, `crates/ferrobase-listen/tests/framed_connection.rs` | `crates/ferrobase-listen/src/framed/mod.rs` |
| 4 | `crates/ferrobase-js/src/listeners.rs`, `crates/ferrobase-js/tests/listeners_load.rs` | `crates/ferrobase-js/src/{table.rs,engine.rs,runtime.rs,error.rs,pool.rs,server_module.js,instance.js,lib.rs}`, `client/src/server.d.ts`, `client/tests/server-types.test.ts` |
| 5 | `crates/ferrobase-js/src/listener_call.rs`, `crates/ferrobase-js/src/web/listener.js`, `crates/ferrobase-js/tests/listeners_call.rs` | `crates/ferrobase-js/src/{shared.rs,call.rs,side.rs,primitives.rs,pool.rs,server_module.js,lib.rs}` |
| 6 | `crates/ferrobase/src/listener_service.rs`, `crates/ferrobase/tests/js_listeners.rs`, `crates/ferrobase/tests/fixtures/listeners/` | `crates/ferrobase/src/{lib.rs,listener_settings.rs,server_code_settings.rs,serve_settings.rs,config_command.rs,main.rs}`, `crates/ferrobase-log/src/sentry.rs` |
| 7 | — | `crates/ferrobase/src/{listener_service.rs,lib.rs,live.rs}`, `crates/ferrobase/tests/js_listeners.rs` |
| 8 | `example/packages/notes/server/{hello-listener.ts,hello-listener.test.ts}` | `crates/ferrobase/src/{test_server.rs,dev/session.rs,listener_settings.rs}`, `client/src/testing.ts`, `client/tests/testing.test.ts`, `example/packages/notes/{manifest.ts,server/index.ts}` |
| 9 | `crates/ferrobase-js/examples/listener_frame_cost.rs` | `README.md`, `client/README.md`, `docs/specs/2026-12-14-js-3c-registries-listeners-design.md` (a section 18 like section 17), `docs/specs/2026-11-30-ferrobase-design.md` (the five changes), `crates/ferrobase/src/server_code_settings.rs` (only by ruling 20), this plan (answers of B1-B6) |

## Names that the tasks share

| Name | Defined in | Used in |
|---|---|---|
| `framer::{NextFrame, Framer, FrameEvent, FrameLimits}` | Task 1 | 3, 5 |
| `framed::{FramedHandler, FramedShared, ListenerSpec, StopKind}`, `framed::calls::{ListenerCalls, ListenerConnection, ConnInfo, CallEnd, CallResult, Writer}`, `framed::counts::{FramedCounts, CloseReason}` | Task 2 | 3, 6, 7, 8 |
| `framed::connection::run_connection`, `framed::output::Output`, `framed::budget::ByteBudget` | Task 3 | 6, 7 |
| From mail-1a: `ferrobase_listen::{Listener, ListenLimits, TlsMode, ConnThrottle, Handler, Conn, ListenerCounts, ListenError}`, `listen_throttle::AuthConnThrottle`, `bind_std`, `BindPlan` | mail-1a | 2, 3, 6, 7 |
| `RegistrationKind::Listener`, `Registrations::listeners: BTreeMap<String, ListenerEntry>`, `listeners::{ListenerEntry, ListenerOptions, check_definition}` | Task 4 | 5, 6, 7, 8 |
| `Class::Listener`, `TopTarget::Listener`, `CallTarget::Listener`, `Pool::listener_call`, `listener_call::{ListenerCallInput, ListenerSlot, ConnIdentity, ListenerAuth}`, `PoolSettings::{listener_calls, listener_wait}` | Task 5 | 6, 7 |
| `listener_service::{JsListeners, LiveListenerCalls}`, `ListenerSettings` (keys `listeners.*`) | Task 6 | 7, 8, 9 |

## Facts of the built code

Checked at `7330ab6b` (`origin/main`) on 2026-12-18. A fact that turns out different is not a reason to guess: the implementer writes the difference below the item and reports the tasks that it changes.

- **L1.** `crates/ferrobase/src/listener_settings.rs`: `MAX_BINDS = 64` (:19); `KEYS` with `listeners.bind` (`Place::Deployment`, repeat) (:22); `ListenerBind { package, name, address }` (:26); `parse_binds` (:40), `parse_one` (:51; only `<package>.<name>=<loopback>:<port>/plain`; other forms `listener_needs_tls` or `invalid_config`); `resolve(layers, registry)` (:75); `Bound { sockets: BTreeMap<PackageName, BTreeMap<String, TcpListener>>, ports: BTreeMap<String, u16> }` (:87); `declared()` (:104; Rust decls only); `server_ports()` (:111); `check_binds(app, binds, http_port, tls)` (:127; `listener_unknown`, `listener_port_conflict`, `invalid_config` for a name bound twice); `bind(app, binds, states, http_port, tls)` (:162; `listener_bind`; `info` `listener_bound`; `listener_not_bound` for an inactive package); `KeptListeners` (:187-223; used by `dev`, `dev/session.rs:939,1101,1363,1631`).
- **L2.** `crates/ferrobase/src/lib.rs`: `App::load_in` (:1584); `check_binds` (:1603); `bind` (:1855); `RustStart.listeners` (:1871); the ready line adds `listeners` (:1147-1149, :2047); the stop order after the select (:1277-1372: operations, backup, TLS, trim, control, `hub.close_all`, `rust.stop()`, mail, push, files, hub, cron, jobs, database, `pool.retire()`, log).
- **L3.** `crates/ferrobase-packages/src/manifest.rs`: `is_listener_name` (:574, `^[a-z][a-z0-9-]{0,31}$`); `Capabilities.listen` (:71-73); `check_capabilities` (:589-616). `crates/ferrobase-packages/src/rust.rs:37-44` `ListenerDecl { name, port }`.
- **L4.** No flag `--listen` exists; the key comes from `--set listeners.bind=…` or `FERROBASE_LISTENERS_BIND` (`serve_settings.rs:80`, `:97-120`; `config_command.rs:639`).
- **L5.** `crates/ferrobase-data/src/grants.rs`: `Capability { Fetch, Sql, Listen }` (:11); `Grants { fetch, sql, listen }` (:45); `allows_listen` (:116); `PackageGrants` (:233); `check_listeners(&self, package: &PackageName, names: &[String]) -> Result<(), String>` (:271; `Err` is the first short name with no grant). No load path calls it. Grants travel in `Bundle.grants` (`crates/ferrobase-js/src/bundle.rs:49`); the load check point is `pool.rs:576` (`Registrations::check_with(table, schema, stacks, &settings.registries, &bundle.access)`).
- **L6.** `crates/ferrobase-js/src/table.rs`: `RegistrationKind` (:39; `of_name` :68, `function_name` :86); `RawRegistration` (:111; fields package, kind, collection, operation, job, name, spec, payload, attempts, method, path, public, stream, function, position, too_long); `Registration` (:152); `Registrations` (:208; …, `registries`); `check` (:235), `check_with` (:272), `add` (:366), `refuse_with(code, …)` (:445-452), `check_registry` (:467). `LoadError::Registration { code, message, position }` (`error.rs:59`). The table text of the hash: `engine.rs` about :590-619 (`registration_text`). The native `register` reads the record fields: `runtime.rs:1219-1280`.
- **L7.** `crates/ferrobase-js/src/server_module.js`: `register(...)` (:224-258); `P.register` gives -1 after the load (`unavailable_here`, :174) and -2 for too many; `registryCopy` (:496); `registriesOf` (:545); `routeRegister` (:572); `bind()` (:1865, no `listeners`); `ownOption` (:1249); `runCall(kind, index, input)` (:1786; `runRegistry` :1616); `sideRequest(op, h, fields)` (:1010); `makeView` (:1380). `crates/ferrobase-js/src/instance.js:5-25` re-exports each member. `crates/ferrobase-js/src/web/route.js`: `runRoute` (:75), `noCallerDb` (:13). `crates/ferrobase-js/src/web/streams.js:453` writes a body in 64 KiB chunks with `bodyRequest('body.write', …)`.
- **L8.** `crates/ferrobase-js/src/shared.rs`: `Class` (:27; `index` :44, `is_route` :55); `TopTarget` (:62); `TopCall` (:106); `CallError` (:125); `Threads` (:472; `new(.., (after_calls, route_calls, stream_calls, registry_calls), …)` :508); `choose` (:650; `half_taken = route + registry >= route_calls`); `Place` (:693; drop :723); `PlaceWait` (:864); `wait_for_place` (:884); `Place::run` (:1267; `only` pins the generation :1294); `attempt` (:1315-1352); `serve_at_once` (:1551; refuses kinds that wait on a peer inside a transaction :1591); `side_context` (:1599). `call.rs`: `CallTarget` (:33). `side.rs`: `SideKind` (:20), `side_kind` (:76), `waits_on_a_peer`/`takes_permit`/`is_global` (~:145-186), `unavailable_here` (:192), `refused_in_transaction` (:202), `CHUNK_BYTES` 64 KiB (:207), `SideContext` (:459). `primitives.rs`: `fresh_caller` (:612), `route_rules` (:638; `insufficient_scope` :664).
- **L9.** `crates/ferrobase-js/src/pool.rs`: `PoolSettings` (:52; `idle_runtimes` :66; `Default` :119; `refusal` :184); `Pool::start` (:701); `hold_current` (:1462); `RouteHold` (:316); `swapped()` (:861); `retire()` (:1730). `registries.rs`: `Pool::call_registry` (:303; the model of a top-level call with a hold, a place, a span and `record_end`).
- **L10.** `crates/ferrobase-js/src/route_call.rs`: `RouteIdentity` (:24), `CallerGone` (:38), `CallerCheck` (:42), `Recheck` (:53), `RouteScopes` (:69). `crates/ferrobase/src/routes_http.rs`: `AuthRouteCaller` (:122), `caller` (:216; `authenticate` in `spawn_blocking`), `TokenCheck` (:243-252).
- **L11.** `crates/ferrobase-sync/src/auth.rs`: `Identity` (:82), `AuthRefusal` (:103), `Authenticator::authenticate(&self, token) -> Result<Identity, AuthRefusal>` (:144-150).
- **L12.** `crates/ferrobase-auth/src/throttle.rs`: `LimitClass { A, M, T, P, S, G, R }` (:34); `ThrottleKey` (:54); the rules (:211-224; G: 600 a 5 min by address); `Throttle::{new, check, fail, clear}`. `crates/ferrobase-auth/src/http/address.rs:67` `limit_key(ip)` (/32, /64). Route bearers do not count failures in T today.
- **L13.** Settings: `crates/ferrobase/src/server_code_settings.rs` (`ServerCodeSettings` :54, `shared_idle_runtimes` :68, `KEYS` :154 with `serverCode.sharedIdleRuntimes` :161, `pool()` :211, `routes()` :250, `ROUTE_FLAGS` :135, `RouteFlags` :406 flattened in `main.rs` serve :1780-1861, test-server :1863-1865, dev :1891-1932); `serve_settings.rs` `registry_with` (:70-91), `dev_registry` (:97-120); `config_command.rs` `default_of` (~:560-648).
- **L14.** `crates/ferrobase/src/test_server.rs`: `run` (:100), the ready closure (:114-123; `listeners` when present); the harness clock `ShiftedClock` (`crates/ferrobase-data/src/shifted_clock.rs:20`; `advance` :47; `sleep_until` :88). `Clock` (`crates/ferrobase-data/src/database.rs:162`), `SystemClock` (:177), `TestClock` (:198, test-support).
- **L15.** `client/src/testing.ts`: `startServer(options: { app, prebuilt?, env? })` (:147), `launch` (:72), `isReady` (:67; ignores `listeners`); no `listeners` member. `client/src/server.d.ts`: `routes` (:366), `Registries` (:379), `registries` (:403); no `listeners`.
- **L16.** `crates/ferrobase-log/src/sentry.rs:21` `SENTRY_TEXT_FIELDS` (no `listener`); `crates/ferrobase/src/trace.rs:40` `route_span`, `:65` `record_end`.
- **L17.** `crates/ferrobase-tls/src/conn_cap.rs:83-97` `ConnCap::logged(listener, clock, max_open, max_per_peer)` (mail-1a's layer uses it, fact M2).
- **L18.** Example app: `example/packages/notes/server/index.ts` (imports `./routes`), `manifest.ts` (`defineManifest`), `routes.test.ts` (copies the app, builds it, `startServer({ app, prebuilt })`); `example/vitest.config.ts`.
- **L19.** Workspace: `members = ["crates/*"]`; at `7330ab6b` no `ferrobase-listen` crate exists; mail-1a makes it (facts M1-M8).

The facts M1-M8 are the interfaces of mail-1a's plan (`/Users/nas/code/ferrobase-mail/docs/plans/2026-12-17-mail-1a.md`), not yet built. After mail-1a merges, the implementer checks each against the code and writes each difference below it.

- **M1.** `ferrobase_listen` (mail-1a Task 4): `TlsMode { Implicit, StartTls, Plain }`; `ListenLimits { max_open, max_per_peer, pending_handshakes, handshake }`; `trait ConnThrottle { fn admit(&self, peer: SocketAddr) -> bool }`; `trait Accept`; `trait Handler { fn serve(&self, conn: Conn) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> }`; `Conn` (`peer`, `local`, `tls`, `can_start_tls`, `start_tls`, `read_idle(limit, close)`, `read_line(max)`, `stopping() -> watch::Receiver<bool>`; `AsyncRead` and `AsyncWrite` over its buffer); `ListenerCounts { open, accepted, refused_open, refused_peer, refused_throttle, closed_idle, closed_handshake, closed_stop, dropped_before_tls }`; `ListenError`; `Listener::{serve(sockets, mode, tls, limits, throttle, handler, stop), serve_from, counts, local_addrs, stop(grace)}` (mail-1a plan lines 286-323).
- **M2.** The accept order of mail-1a: accept, the cap (`ConnCap::logged("listen", …)`), then `throttle.admit`; a refusal drops the socket with no byte and one `debug` line (mail-1a ruling 9, Task 4 rules).
- **M3.** Class L: `LimitClass::L`, `requests(600, 5 minutes)` by address (mail-1a Task 1, ruling 9); `listen_throttle::AuthConnThrottle` implements `ConnThrottle` over it (mail-1a Task 8, `crates/ferrobase/src/listen_throttle.rs`).
- **M4.** The stop of mail-1a: the `stop` watch or `Listener::stop(grace)` stops the accepts, sets `stopping` of each `Conn`, waits `grace` for each handler task, then aborts the rest (`closed_stop`).
- **M5.** The feature `test-support` of `ferrobase-listen` and its place in the clippy list (mail-1a ruling 24).
- **M6.** `listener_settings` after mail-1a Task 7: the three forms of `listeners.bind`, `BindPlan`, `bind_std` (`crates/ferrobase-tls/src/listener.rs`, public), the test of mail-1a ruling 21 (a TLS form of a JS name is `listener_needs_tls`); `dev` and `test-server` bind each Rust listener in `Plain` (mail-1a ruling 22).
- **M7.** `PackageContext::take_bound`, `BoundListener` and `RustStart { tls, throttle }` (mail-1a Task 6, Task 8); the bound Rust listeners start in `rust_runtime.rs`.
- **M8.** The fixtures of mail-1a's crate tests (`crates/ferrobase-listen/tests/{plain.rs,tls.rs}`), the model of the tests of Tasks 2 and 3.

## Facts to verify (Part B)

- **B1 (Task 4).** The bundle's `PackageGrants` is in scope at `pool.rs:576` for each load, the first and each swap. Test R4. When a swap path loads with other grants, the implementer names it.
- **B2 (Task 5).** A top-level call of a new class can run with `route: None` and a `SideContext` field for the listener slot, with no change of the place code other than the class counters. Test D1.
- **B3 (Task 6).** The first pool start of `start()` comes before `lib.rs:1855` (the bind) and after `lib.rs:1603`; the defined listener names can be read from `live.current().pool` there. Test N1.
- **B4 (Task 6).** `test-server`'s harness clock (`ShiftedClock`) can be given to the listener service as an `Arc<dyn Clock>`. Test T13 of Task 8.
- **B5 (Task 7).** `Live::replace` (`live.rs:148`) and the operation drain give a point where the listener service learns of a swap (`Pool::swapped()` of the new pool, or a watch of `Live`). Test W1.
- **B6 (Task 9).** The frame cost: the median of 1,000 frames of the `hello` listener on the Linux machine, with `serverCode.sharedIdleRuntimes` 0 and 1 (ruling 20).

### Answers of B1-B6 (Task 9, 2026-12-20)

- **B1: holds.** The `PackageGrants` of the bundle is in scope at each load, the first and each swap, and `check_listeners` runs there (test R4, with its twin that loads with the grant). The grants of an app package come from its manifest (`row_grants`, as for `fetch` and `sql`); an operator package uses its stored grants. No swap path loads with other grants.
- **B2: does not hold.** A listener call cannot run with `route: None`. It needs `route: Some(RouteChannels::for_listener)` and `seq: Some(CallSeq)`. The build added the field `TopCall.listener`, the side request `listener.frame` (the frame), `CallError::Floating` (a write that the call did not await) and `Pool::hold_listener`. `RouteChannels::for_listener` has `admin` true after the rebase on main; the final review must check it (spec section 18, item 16).
- **B3: holds.** The first pool start comes after `check_binds` and before the bind of the sockets. The names that the generation defines are read from the pool there, and `check_js_binds` runs between the pool start and the bind (test N1). `check_binds` still checks the Rust names before the database opens.
- **B4: holds.** The `ShiftedClock` of the `test-server` harness is given to `JsListeners` as the `Clock` of the idle and frame limits (test T13); `/_test/clock` moves them. The call limit stays on the real timer.
- **B5: holds, with a new watch.** `Live::replace` and the operation drain give the point. The listener service uses one swap watch for each generation (the pool and its code number), made on `Live::replace`. A dev restart is a swap with `SWAP_LIMIT` 15 s (spec section 18, "Other changes").
- **B6: measured on macOS (Apple Silicon), not Linux** (the Linux machine was busy). `cargo run --release -p ferrobase-js --features test-support --example listener_frame_cost`, 1,000 frames of `PING` to `notes.hello`, one shared thread with one place. With `sharedIdleRuntimes` 0 the median of one frame was 4,845 µs (4,811 µs in a second run; 99th percentile 5.6 ms). With `sharedIdleRuntimes` 1 it was 81 µs (99th percentile 90 µs). The load average of the machine was about 10 at the start of each run, so the numbers are an upper bound for an idle machine. 4.8 ms is more than 2 ms, so ruling 20 applies: the rule is `ServerCodeSettings::pool_for(listeners)` and `App::can_define_listeners()` (the bundle is not known when the settings are made, so the rule reads the `listen` grants of the app packages), with the test `idle_runtimes_default_with_listeners`. A run on the Linux machine can change the numbers; the rule does not need it.

---

### Task 1: The framer

**Files:** see the File Map.

**Interfaces:**
- Produces:

```rust
// crates/ferrobase-listen/src/framer.rs
/// The form of the next frame (spec 8.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NextFrame { Line, Bytes(usize), Until(Vec<u8>) }
/// The limits of one listener: `maxLine` and `maxFrame`.
#[derive(Debug, Clone, Copy)]
pub struct FrameLimits { pub max_line: usize, pub max_frame: usize }
/// What the framer found in the bytes that it holds.
#[derive(Debug, PartialEq, Eq)]
pub enum FrameEvent { Frame(Vec<u8>), NeedMore, Overflow }
/// Splits the bytes of one connection into frames. It never decodes text.
pub struct Framer { /* buffer, next, limits, started: bool */ }
impl Framer {
    pub fn new(limits: FrameLimits) -> Framer;          // next = Line
    pub fn set_next(&mut self, next: NextFrame);
    /// Adds bytes that the socket gave.
    pub fn push(&mut self, bytes: &[u8]);
    /// The next frame, or NeedMore, or Overflow (the framer then holds no more bytes).
    pub fn next_frame(&mut self) -> FrameEvent;
    /// True when the current frame has its first byte (the frame time limit runs).
    pub fn started(&self) -> bool;
    /// Bytes held, for the byte budget.
    pub fn held(&self) -> usize;
}
```

**Rules:** spec 8.4 exactly: `Line` removes the LF and a CR just before it; a CR in the middle stays; more than `max_line` bytes before the LF is `Overflow`. `Bytes(n)`: exactly `n` bytes. `Until(text)`: the lines up to the first line equal to `text` without its line end; the frame holds the lines with their line ends; the terminator line is not in the frame; more than `max_frame` bytes before the terminator is `Overflow`. Bytes after a frame stay for the next frame.

- [ ] **Step 1: Write the failing tests** (unit tests in `framer.rs`; spec 8.15 test 1): **F1** a line split over many pushes; **F2** CRLF and LF; **F3** a CR in the middle stays; **F4** a line of `max_line` bytes passes, `max_line + 1` is `Overflow`; **F5** `Bytes(5)` from one-byte pushes; **F6** `Until(".")` with the terminator in the middle of a push, and the bytes after it are the next `Line`; **F7** `Until(".")` and a line `"..."` does not end the frame; **F8** `Until` over `max_frame` is `Overflow`; **F9** `started()` is false at a frame boundary and true after one byte.
- [ ] **Step 2: Wrong body** (`next_frame` returns `NeedMore`); run `cargo test -p ferrobase-listen --lib framer` — Expected: FAIL.
- [ ] **Step 3: Implement.** Mutation-check F4, F7, F8.
- [ ] **Step 4: Run** the same — Expected: PASS. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase-listen
git commit -m "listen: a framer of lines, counts of bytes and lines up to a terminator"
```

### Task 2: The framed handler on mail-1a's layer: the bridge, the connect and the counts **[Security]**

**Files:** see the File Map.

**Interfaces:**
- Consumes: Task 1; facts L14, M1-M5, M8; rulings 12, 13, 22, 24.
- Produces:

```rust
// crates/ferrobase-listen/src/framed/calls.rs
/// What the crate tells the server code side about a connection.
pub struct ConnInfo { pub listener: String, pub connection: String, pub peer: std::net::SocketAddr }
/// The end of one listener call.
pub enum CallEnd { Done(CallResult), Close /* a throw, a limit, a wrong result, session ended: close with the reply */ }
/// A valid result (spec 7): the state is kept by the server-code side; the crate needs only these.
pub struct CallResult { pub next: NextFrame, pub close: bool }
/// The output buffer of a connection, for `ctx.write` (Task 3 fills it).
#[derive(Clone)] pub struct Writer { /* Arc<output::Output> */ }
/// One connection seen from the server code.
pub trait ListenerConnection: Send {
    fn on_connect(&mut self, writer: Writer) -> Option<Pin<Box<dyn Future<Output = CallEnd> + Send + '_>>>; // None: no onConnect
    fn on_frame(&mut self, frame: Vec<u8>, writer: Writer) -> Pin<Box<dyn Future<Output = CallEnd> + Send + '_>>;
}
/// The bridge to the server code (ruling 13).
pub trait ListenerCalls: Send + Sync {
    /// A hold on the current generation for the connection; None when the generation does not define the listener.
    fn connect(&self, info: &ConnInfo) -> Option<Box<dyn ListenerConnection>>;
}
// crates/ferrobase-listen/src/framed/counts.rs (ruling 24)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CloseReason { Peer, Close, Idle, FrameSlow, FrameTooLarge, Swap, Stop, CallFailed, SessionEnded, Busy, NotDefined }
pub struct FramedCounts { /* closed by reason; a watch for tests */ }
impl FramedCounts { pub fn closed(&self, r: CloseReason) -> u64; pub fn changed(&self) -> tokio::sync::watch::Receiver<u64>; }
// crates/ferrobase-listen/src/framed/mod.rs
pub struct ListenerSpec { pub name: String, pub limits: FrameLimits, pub idle: Duration, pub close_reply: Vec<u8> }
pub enum StopKind { Run, Swap, Stop }   // Task 3 uses Swap and Stop; Task 7 sends them
/// What all connections of one JS listener share.
pub struct FramedShared { pub calls: Arc<dyn ListenerCalls>, pub budget: Arc<ByteBudget> /* Task 3 */, pub clock: Arc<dyn Clock>,
                          pub counts: Arc<FramedCounts>, pub frame_limit: Duration, pub stop: watch::Receiver<StopKind>, pub ids: Arc<dyn IdSource> }
/// A mail-1a `Handler`: for each `Conn`, it asks `calls.connect`, then runs the frames (Task 3).
pub struct FramedHandler { pub spec: ListenerSpec, pub shared: Arc<FramedShared> }
impl ferrobase_listen::Handler for FramedHandler { … }
/// The ids of connections: a ULID text of the clock time and a counter in production; a fixed list in tests.
pub trait IdSource: Send + Sync { fn next(&self) -> String; }
```

**Rules:** the caps and class L are not code of this task: a JS listener is a mail-1a `Listener` in `Plain` mode (ruling 22), so a refused connection never reaches `FramedHandler::serve`. `serve` makes the `ConnInfo` (listener name, a new connection id, `conn.peer()`), calls `ListenerCalls::connect`; `None` closes the `Conn` with no byte and counts `NotDefined`. Else it gives the `Conn` and the connection to `run_connection` (Task 3; in this task a body that closes at once with no byte and counts `Close`). No log line holds a byte; the peer is in `debug` lines only.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase-listen/tests/framed_connect.rs` (a mail-1a `Listener::serve` on `127.0.0.1:0` in `Plain` mode with the `FramedHandler`, a fake `ListenerCalls` that records each `ConnInfo`, a throttle that admits all, and a fixed `IdSource`; the fixtures of mail-1a's `plain.rs`, fact M8): **C1 `connect_gets_the_info`** (the fake saw the listener name, the first fixed id and the client's address). **C2 `a_listener_the_generation_lacks_closes_with_no_byte`** (the fake gives `None`: the client reads EOF with 0 bytes; `closed(NotDefined) == 1`; twin: the fake gives a connection, `NotDefined` stays 0). **C3 `a_cap_refusal_never_reaches_the_handler`** (`ListenLimits.max_open = 1`: the second client reads EOF; mail-1a's `refused_open == 1`; the fake's `connect` count stays 1). **C4 `a_throttle_refusal_never_reaches_the_handler`** (a throttle that refuses the second; `refused_throttle == 1`; the `connect` count stays 1). **C5 `no_log_line_holds_a_byte`** (a captured `tracing` subscriber at `trace`; the client sends `secret-word`; no line holds it).
- [ ] **Step 2: Wrong bodies** (`serve` drops the `Conn` with no call of `connect`); run `cargo test -p ferrobase-listen --features test-support --test framed_connect` — Expected: FAIL on C1, C2.
- [ ] **Step 3: Implement.** Mutation-check C2 (`None` handling). C3 and C4 hold mail-1a's order with this handler; when either passes before the code, that is expected (the layer is mail-1a's); the implementer mutation-checks them by giving the handler's `connect` count to a scratch `Listener` with no cap and sees C3 fail.
- [ ] **Step 4: Run** the same and `cargo test -p ferrobase-listen --features test-support` (mail-1a's tests stay green) — Expected: PASS. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase-listen
git commit -m "listen: a framed handler for JS listeners on the listen layer, with its bridge and counts"
```

### Task 3: The connection loop, the time limits, the output and the byte budget

**Files:** see the File Map.

**Interfaces:**
- Consumes: Tasks 1, 2.
- Produces:

```rust
// crates/ferrobase-listen/src/framed/budget.rs
/// The bytes of frames and output buffers of all connections (`listeners.bufferMb`).
pub struct ByteBudget { /* tokio::sync::Semaphore of bytes */ }
impl ByteBudget { pub fn new(bytes: usize) -> Arc<ByteBudget>; pub async fn reserve(self: &Arc<Self>, n: usize) -> Reserved; pub fn free(&self) -> usize; }
// crates/ferrobase-listen/src/framed/output.rs
pub const OUTPUT_BYTES: usize = 256 * 1024;
pub struct Output { /* bytes queued, at most OUTPUT_BYTES, each reserved from the budget; a Notify for the socket side */ }
impl Writer { /// Waits until the bytes are in the buffer (spec 8.7). Err when the connection is gone.
              pub async fn write(&self, bytes: &[u8]) -> Result<(), Gone>; }
// crates/ferrobase-listen/src/framed/connection.rs
/// Runs the frames of one mail-1a `Conn` (its `AsyncRead`/`AsyncWrite`; `read_idle` is not set, ruling 23).
pub async fn run_connection(conn: ferrobase_listen::Conn, info: ConnInfo, listener_conn: Box<dyn ListenerConnection>, spec: &ListenerSpec, shared: Arc<FramedShared>);
```

**Rules (spec 8.3-8.7, 8.9):**
- The stop of mail-1a (`Conn::stopping()` true, fact M4) is the same as `StopKind::Stop`; the `StopKind` watch of `FramedShared` carries `Swap` (Task 7).
- `on_connect`, then loop: read into the framer only while no call runs; each read reserves its bytes from the budget before the read (a reservation that waits stops the reading of that socket); a frame goes to `on_frame`; after a call, send the output, then set `next` and read again.
- Idle limit: no first byte of a frame for `spec.idle` after the last call ended → close with the reply (`Idle`). Frame limit: `settings.frame` from the first byte of a frame → `FrameSlow`. Both on `shared.clock` (`Clock::sleep_until`).
- `Overflow` → reply, close (`FrameTooLarge`); the framer reads no more of it.
- `CallEnd::Close` → reply, close (`CallFailed`). `close: true` → send the rest of the output, then close (`Close`); the rest must go in `settings.frame`, else cut.
- Close reply: the reply bytes are written with the frame limit, then the socket shuts down. The peer closing → `Peer`.
- `StopKind::Swap`: an idle connection (no call) gets the reply and closes at once (`Swap`); a busy one closes after its call ends. `Stop`: the same at once, and a call in flight is dropped (`Stop`).
- `Writer::write` after the connection ended gives `Gone`.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase-listen/tests/framed_connection.rs` (each through a mail-1a `Listener` in `Plain` mode with the `FramedHandler`, as Task 2) with a scripted fake `ListenerConnection` (each call answers from a list; a gate holds a call) and `TestClock`: **T1 `three_frames_run_in_order_one_at_a_time`** (the second frame is not given while the first call is held by a gate; the counts and the order of calls prove it). **T2 `one_byte_then_nothing_is_cut`** (frame limit 0 on the test clock moved by 1 ms: the reply is read, then EOF, `closed(FrameSlow)`; the twin with one hour stays open, proved by a later frame that the fake sees). **T3 `idle_closes_with_the_reply`** (same form). **T4 `an_overflow_sends_the_reply_and_closes`**. **T5 `close_true_sends_the_rest_then_closes`**. **T6 `a_call_that_fails_closes_with_the_reply`**. **T7 `swap_closes_idle_at_once_and_busy_after_its_call`** (spec 8.15 test 10, crate half). **T8 `stop_closes_all`**. **B1 `write_waits_when_the_buffer_is_full`** (a peer that reads nothing; a write of 300 KiB does not resolve until the peer reads; a probe proves it). **B2 `the_budget_returns_after_close`** (`free()` equals the start value after each connection of T1-T8 closed). **B3 `a_read_waits_for_the_budget`** (budget smaller than one frame: the socket is not read until another connection frees bytes).
- [ ] **Step 2: Wrong bodies** (no limits; `write` resolves at once); run `cargo test -p ferrobase-listen --features test-support --test framed_connection` — Expected: FAIL.
- [ ] **Step 3: Implement.** Mutation-check T2, T3, T4, B1, B3.
- [ ] **Step 4: Run** the same, `--test framed_connect` and mail-1a's `--test plain` — Expected: PASS. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase-listen
git commit -m "listen: the connection loop, its time limits, the output buffer and the byte budget"
```

### Task 4: `listeners.define` and the load checks **[Security]**

**Files:** see the File Map.

**Interfaces:**
- Consumes: facts L3, L5, L6, L7.
- Produces:

```rust
// crates/ferrobase-js/src/listeners.rs
pub const MAX_LISTENERS_PER_PACKAGE: usize = 16;
pub const DEFAULT_MAX_LINE: usize = 8 * 1024;      pub const MAX_MAX_LINE: usize = 64 * 1024;
pub const DEFAULT_MAX_FRAME: usize = 1024 * 1024;  pub const MAX_MAX_FRAME: usize = 8 * 1024 * 1024;
pub const DEFAULT_IDLE: Duration = 5 min;          // 1 s ..= 1 h
pub const MAX_CLOSE_REPLY: usize = 512;
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListenerOptions { pub port: u16, pub max_line: usize, pub max_frame: usize, pub idle: Duration, pub close_reply: Vec<u8>, pub has_connect: bool }
#[derive(Debug, Clone)]
pub struct ListenerEntry { pub package: PackageName, pub name: String /* full */, pub options: ListenerOptions, pub index: usize /* in the table */ }
// table.rs: RegistrationKind::Listener ("listener"); Registrations::listeners: BTreeMap<String, ListenerEntry>
// check_with gets `grants: &PackageGrants` (ruling 8)
```

```ts
// client/src/server.d.ts: the types of spec section 7, with `define<S = unknown>(name: `${string}.${string}`, definition: ListenerDefinition<S>): void`
```

**Rules:** JS `listeners.define(name, def)` reads options with `ownOption`; `onFrame` must be a function, `onConnect` a function or absent; it calls `register` with kind `listener`, `name`, `payload` (the JSON of ruling 10), and keeps the two handlers in the table entry. After the load it throws `unavailable_here`. Rust `check_definition` refuses (code `listener_definition`, message names the listener and the option): a name that is not `<package>.<short>` with the package of the module, a short part that fails `is_listener_name`, a second listener of one name, a 17th of one package, `port` outside 1..=65535, `maxLine` outside 1..=64 KiB, `maxFrame` outside 1..=8 MiB, `idleMs` outside 1 s..=1 h, `closeReply` over 512 bytes (UTF-8). Then `check_listeners(package, shorts)` (`capability_missing`).

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase-js/tests/listeners_load.rs` (bundles built as the registry load tests do): **R1 `a_good_definition_loads`** (the entry has the defaults); **R2 `each_bad_option_is_refused`** (one case for each rule above, each with its message; the twin of R1 passes); **R3 `define_after_load_is_unavailable_here`**; **R4 `an_ungranted_listener_refuses_the_bundle`** (`capability_missing`; the twin with the grant loads; B1); **R5 `the_hash_covers_a_listener`** (two loads with another `idleMs` give other hashes; `registration_differs` for a load that defines by `Math.random()`). In `client/tests/server-types.test.ts`: **R6** the types compile and a wrong `next` is a type error.
- [ ] **Step 2: Wrong bodies** (`check_definition` passes all); run `cargo test -p ferrobase-js --features test-support --test listeners_load`, `pnpm --dir client exec vitest run tests/server-types.test.ts` — Expected: FAIL.
- [ ] **Step 3: Implement.** Mutation-check each R2 case and R4.
- [ ] **Step 4: Run** the same, and `cargo test -p ferrobase-js --features test-support --test registries_load` (the `check_with` signature change) — Expected: PASS. Known-breakable: each caller of `check_with`. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase-js client
git commit -m "js: listeners.define with its load checks and the listen grant"
```

### Task 5: The listener call **[Security]**

**Files:** see the File Map.

**Interfaces:**
- Consumes: Task 4; facts L8-L11.
- Produces:

```rust
// crates/ferrobase-js/src/listener_call.rs
/// The identity of a connection (ruling 14): kept in Rust, never in the state.
pub struct ConnIdentity { pub user: ferrobase_data::User, pub scopes: Option<RouteScopes>, pub recheck: Recheck }
/// Checks a bearer for `ctx.authenticate` (the binary gives it; ruling 14).
pub trait ListenerAuth: Send + Sync {
    fn authenticate(&self, token: zeroize::Zeroizing<String>, peer: IpAddr) -> Pin<Box<dyn Future<Output = Result<ConnIdentity, ListenerAuthError>> + Send>>;
}
/// The per-connection slot that a call reaches through its SideContext.
pub struct ListenerSlot { pub writer: ferrobase_listen::calls::Writer, pub identity: Mutex<Option<ConnIdentity>>, pub auth: Arc<dyn ListenerAuth> }
pub struct ListenerCallInput { pub listener: String, pub connection: String, pub peer: String, pub state: Option<String> /* JSON */, pub frame: Option<bytes::Bytes> /* None: onConnect */ }
/// A valid result: the new state (None: keep), next, close.
pub struct ListenerAnswer { pub state: Option<String>, pub next: NextFrame, pub close: bool }
pub enum ListenerCallFailure { Busy, Invalid(String /* member */), Failed(CallError), SessionEnded }
impl Pool { pub async fn listener_call(self: &Arc<Self>, hold: &RouteHold, entry: &ListenerEntry, input: ListenerCallInput, slot: Arc<ListenerSlot>, limit: Duration, wait: Duration) -> Result<ListenerAnswer, ListenerCallFailure>; }
// shared.rs: Class::Listener (head array grows to 6); choose(): Listener refused when half_taken || listener >= listener_calls
//            half_taken = route + registry + listener >= route_calls
// PoolSettings: listener_calls (default a quarter, min 1; refusal of 0), listener_wait (5 s)
// TopTarget::Listener { name, index }, CallTarget::Listener; SideKind::{ListenerWrite, ListenerAuthenticate}
```

**Rules:**
- Before the call: the recheck of the slot's identity (ruling 15); `CallerGone` clears it.
- JS `ctx` (spec 7): `listener`, `connection`, `peer: { address }`, `tls: null`, `state` (a parse of the kept JSON, or null), `user` (or null), `db` (`db.as(user)`, or `noCallerDb` that throws `unavailable_here`), `admin: { db }`, `authenticate(token)`, `write(data)`. Frozen.
- The result goes through `registryCopy`; `undefined` is the empty result; an unknown member, a `next` out of range (`bytes` 1..=`maxFrame`; `until` 1..=64 bytes of ASCII with no CR or LF), or a state whose JSON is over 64 KiB is `Invalid(member)` with the `warn` line `listener_result_invalid` (field `member`).
- A throw, a timeout, out of memory or a thread restart is `Failed` (an `error` event with the mapped stack in the span `ferrobase.listener`); `Floating` work (a `write` not awaited) is `Failed`.
- `listener.write`: the slot's writer; text is sent as UTF-8; 64 KiB pieces from the JS half for a write over 1 MiB; refused in the writer scope (`unavailable_here`). `listener.authenticate`: `ListenerAuth`; success sets the identity and returns the user; failure throws `invalid_token`; refused in the writer scope.
- Writes of `ctx.db` run `fresh_caller` with the identity's `Recheck` and the scopes (`insufficient_scope`).

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase-js/tests/listeners_call.rs` (a pool with a fixture bundle; a fake `ListenerAuth` that knows two tokens; a `Writer` from `ferrobase-listen` test support that records bytes): **D1 `on_connect_writes_and_sets_state`** (B2). **D2 `the_state_goes_to_the_next_call`** (three calls; a call with no `state` keeps it; spec test 3). **D3 `a_state_over_64_kib_is_invalid`**. **D4 `authenticate_then_db_reads_with_the_rules`** (spec test 5, first half; a wrong token throws `invalid_token`). **D5 `a_state_cannot_forge_a_user`** (spec test 6). **D6 `a_revoke_between_calls_clears_the_user`** (the fake recheck fails; the next call's `ctx.user` is null). **D7 `a_disable_during_a_call_fails_the_next_write`** (`session_ended`). **D8 `write_in_a_transaction_is_unavailable_here`**. **D9 `listener_places`** (with `listener_calls` 1 held by a gate, a second call with a wait of 0 is `Busy`; an `after` run still gets a place; spec test 8). **D10 `a_thread_restart_keeps_the_state`** (a loop in a route call on the same shared thread restarts it; the state that Rust holds is given to the next call; spec test 4). **D11 `an_unawaited_write_fails_the_call`**.
- [ ] **Step 2: Wrong bodies** (`listener_call` returns `Busy`); run `cargo test -p ferrobase-js --features test-support --test listeners_call` — Expected: FAIL.
- [ ] **Step 3: Implement.** Mutation-check D3, D5, D6, D7, D8, D9.
- [ ] **Step 4: Run** the same and the pool place tests (`git grep -ln 'registry_calls' crates/ferrobase-js/tests`) — Expected: PASS. Known-breakable: tests that pin the place counts or `Class` count. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase-js crates/ferrobase-listen
git commit -m "js: the listener call with Rust-held state, identity, write and its places"
```

### Task 6: Settings, binds of JS listeners and the service in `serve` **[Security]**

**Files:** see the File Map.

**Interfaces:**
- Consumes: Tasks 2-5; facts L1, L2, L4, L13, L16, B3.
- Produces:

```rust
// crates/ferrobase/src/listener_settings.rs: ListenerSettings { max_connections (1_024; ≤100_000), max_per_address (32; ≤10_000),
//   calls (a quarter of the places), wait (5 s; ≤60 s), call_limit (10 s; ≤10 min), frame (60 s; ≤10 min), buffer_mb (256; ≤65_536) }
//   keys listeners.maxConnections, listeners.maxConnectionsPerAddress, listeners.calls, listeners.waitMs, listeners.callLimitMs,
//   listeners.frameMs, listeners.bufferMb; flags --listen (repeat), --listeners-max-connections, … (one for each key)
//   declared(app, js: &BTreeMap<String, ListenerEntry>) ; check_js_binds(binds, js) -> Result<(), StartError>  (ruling 7)
// crates/ferrobase/src/listener_service.rs
pub struct JsListeners { /* one mail-1a Listener for each bound JS name (ruling 22), FramedShared, the StopKind sender */ }
impl JsListeners { pub fn start(sockets: Vec<(ListenerEntry, Vec<std::net::TcpListener>)>, live: Weak<Live>, auth: Arc<dyn ListenerAuth>,
                                throttle: Arc<dyn ferrobase_listen::ConnThrottle> /* AuthConnThrottle, class L */, settings: &ListenerSettings,
                                clock: Arc<dyn Clock>) -> Result<JsListeners, ListenError>;
                   pub fn counts(&self, name: &str) -> Option<(ferrobase_listen::ListenerCounts, Arc<FramedCounts>)>; pub async fn stop(self); }
pub struct LiveListenerCalls { /* Weak<Live>, settings */ }   // impl ferrobase_listen::calls::ListenerCalls
```

**Rules:** the binds of JS names go through the same parse, check (ports) and bind of mail-1a's `listener_settings` as Rust names (`BindPlan`, `bind_std`; fact M6; rulings 3, 19), keyed by full name; each JS listener is `Listener::serve(sockets, TlsMode::Plain, None, limits, throttle, handler, stop)` with the `ListenLimits` of ruling 22; the `Bound.sockets` of a JS package go to `JsListeners`; the ready line map has both kinds. `LiveListenerCalls::connect` takes `hold_current()` of `live.current().pool`, finds the entry by name (`None` when the generation lacks it), and returns a connection that keeps the state JSON and the `ListenerSlot`, and runs `Pool::listener_call` for each call with the settings' limit and wait; `Busy` writes the `warn` line `listener_busy` and closes. The `ListenerAuth` of the binary wraps the `Authenticator` and counts a failure in class T (`throttle.fail(T, limit_key(peer.ip()))`, `crates/ferrobase-auth/src/http/address.rs:67`). The span is `ferrobase.listener` with `listener`, `connection`, `call`. `SENTRY_TEXT_FIELDS` gets `listener`, `connection`, `call` (ruling 18). The stop: `JsListeners::stop` runs after `hub.close_all` and before `rust.stop()`; it writes `info` `listeners_stopped` with the count.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase/tests/js_listeners.rs` (an app fixture with a `hello` listener and a grant; a test client over `tokio::net::TcpStream`): **N1 `bind_checks_stop_the_start`** (an unknown JS name `listener_unknown`; a bind on the HTTP port `listener_port_conflict`; two binds on one port; a plain bind on a non-loopback address `listener_needs_tls`; each with the key; spec test 11; B3). **N2 `hello_quit`** (connect, read `HELLO`, send `AUTH <api token>`, read `OK <id>`, send `QUIT`, read `BYE`, EOF). **N3 `a_wrong_token_counts_in_t`** (after `AUTH bad`, the throttle count of class T for the address is 1). **N4 `the_ready_line_has_the_js_listener`**. **N5 `no_bytes_in_logs`** (a test log subscriber; a session that sends a token and a secret text; neither appears in any line; spec test 12). **N6 `stop_closes_with_the_reply`** (`listeners_stopped` count 1). **N7 `settings_have_their_bounds`** (each key over its largest is refused by `resolve`; `config` default text lists each key). **N8 `caps_and_class_l_hold_for_a_js_listener`** (`listeners.maxConnections` 1: a second client reads EOF with 0 bytes and the pool ran no call; `listeners.maxConnectionsPerAddress` 1 the same; class L through the binary's `AuthConnThrottle` with its budget spent by a test hook: refused; twin: after the first client closes, a new one gets `HELLO`).
- [ ] **Step 2: Wrong bodies** (`JsListeners::start` binds nothing); run `cargo test -p ferrobase --features test-support --test js_listeners` — Expected: FAIL.
- [ ] **Step 3: Implement.** Mutation-check N1 (each code), N3, N5, N8 (the limits not given to `ListenLimits`; the throttle not given).
- [ ] **Step 4: Run** the same, `--test rust_listeners`, `--test settings`, `--test serve` and the config tests (`git grep -ln 'default_of\|listeners.bind' crates/ferrobase/tests`) — Expected: PASS. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase crates/ferrobase-log
git commit -m "serve: binds and calls of JS listeners, their settings and the stop"
```

### Task 7: The swap

**Files:** see the File Map.

**Interfaces:**
- Consumes: Task 6; facts B5, L9.

**Rules (spec 8.9, ruling 25-26):** the service watches the swaps (B5). At a swap: each connection of the old generation gets `StopKind::Swap`; a listener that the new generation does not define keeps its socket, and new connections on it close with no byte (`NotDefined`), with one `warn` line `listener_not_defined` at the swap; a listener that the new generation adds is not bound: one `warn` line `listener_not_bound`. A swap is never refused because of listeners.

- [ ] **Step 1: Write the failing tests** in `js_listeners.rs` (spec test 10, end to end): **W1 `swap_closes_idle_at_once_and_busy_after_its_call`** (the busy call is held by a gate in the fixture's server code through a `kv` wait or the test gate of the pool); **W2 `a_new_connection_runs_the_new_code`** (the greeting text differs); **W3 `a_dropped_listener_closes_new_connections`** (`listener_not_defined` once); **W4 `an_added_listener_is_not_bound`** (`listener_not_bound`).
- [ ] **Step 2: Wrong body** (no swap watch); run `cargo test -p ferrobase --features test-support --test js_listeners` — Expected: FAIL on W1-W4.
- [ ] **Step 3: Implement.** Mutation-check W1 and W3.
- [ ] **Step 4: Run** the same — Expected: PASS. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase
git commit -m "serve: a swap closes the listener connections of the old code"
```

### Task 8: `dev`, `test-server`, the client testing API and the example

**Files:** see the File Map.

**Interfaces:**
- Consumes: Tasks 6, 7; facts L14, L15, L18, B4.
- Produces: `TestServer.listeners: Record<string, { host: string; port: number }>` in `@ferrobase/client/testing` (from the ready line); the auto-binds of ruling 5 in `test_server.rs` and `dev/session.rs` (dev keeps the bound sockets across its restarts with `KeptListeners`); the harness clock given to `JsListeners` in `test-server` (B4); `example/packages/notes/server/hello-listener.ts` (the `hello` example of spec section 7, named `notes.hello`), a `capabilities: { listen: ['hello'] }` in its manifest, and `hello-listener.test.ts`.

- [ ] **Step 1: Write the failing tests:** in `client/tests/testing.test.ts`: **T11 `ready_line_listeners_are_read`** (a fake ready line with `listeners`). In `crates/ferrobase/tests/js_listeners.rs`: **T12 `test_server_binds_each_js_listener`** (a `test-server` child with no `listeners.bind`: the ready line has `notes.hello`; a Rust listener of `fbtest` without a value is not bound). **T13 `clock_advance_closes_an_idle_connection`** (spec test 13: `/_test/clock` past `idleMs`; the peer reads the reply and EOF; the twin with less stays open). **T14 `dev_binds_and_keeps_the_port_across_a_restart`**. In the example: **T15** `hello-listener.test.ts` connects with `node:net`, signs in with a token of `server.signIn`, sends `QUIT`.
- [ ] **Step 2: Wrong bodies**; run `pnpm --dir client exec vitest run tests/testing.test.ts`, `cargo test -p ferrobase --features test-support --test js_listeners`, `cargo test -p ferrobase --features test-support --test dev_command` — Expected: FAIL.
- [ ] **Step 3: Implement.** Mutation-check T13.
- [ ] **Step 4: Run** the same and `pnpm --dir example run test:server` with a release binary in `FERROBASE_BIN` — Expected: PASS. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase client example
git commit -m "test-server and dev bind JS listeners; the example has a hello listener"
```

### Task 9: The frame cost, docs and the full suites

- [ ] **Step 1:** `crates/ferrobase-js/examples/listener_frame_cost.rs`: 1,000 frames of `notes.hello` through `Pool::listener_call` with `idle_runtimes` 0 and 1; print the medians. The controller runs it on the Linux machine (B6). Apply ruling 20 by its result, with a test `idle_runtimes_default_with_listeners` in `server_code_settings.rs` when the rule applies.
- [ ] **Step 2:** `README.md`: "Listeners" (define, the frame forms, the state, identity with API tokens, the binds and `--listen`, loopback only until 3c-3, the settings and their flags, the risks 3, 5, 7 of spec section 15, `CAP_NET_BIND_SERVICE` below port 1024, the log rule). `client/README.md`: `server.listeners`.
- [ ] **Step 3:** The 3c spec: a section 18 "Sub-part 3c-2: the rulings, and what the build changed", one line for each of rulings 2-21 of this plan; the status line. The master spec: the five changes of 3c spec section 12.
- [ ] **Step 4:** This plan: the answers of B1-B6.
- [ ] **Step 5: Run** the full suites on the Linux machine (the controller): `CARGO_BUILD_WARNINGS=deny cargo test --workspace --features ferrobase/test-support,ferrobase-js/test-support,ferrobase-listen/test-support,ferrobase-auth/test-support,ferrobase-sync/test-support`, `pnpm --dir client test`, the example's server tests, and the last commands. Expected: PASS.
- [ ] **Step 6: Commit**

```bash
git add README.md client/README.md docs crates/ferrobase-js/examples crates/ferrobase/src/server_code_settings.rs
git commit -m "docs: listeners on loopback (3c-2)"
```

## Self-review

- **Spec coverage:** 8.1 crates (Tasks 1-6); 8.2 definition and binds (Task 4 checks, Task 6 binds, rulings 2-4, 7); 8.3 life (Tasks 2, 3, 6); 8.4 frames and limits (Tasks 1, 3); 8.5 calls, places, results, failures (Task 5); 8.6 state (Task 5 D2, D3); 8.7 output (Task 3 B1, Task 5); 8.8 identity (Task 5 D4-D7, Task 6 N3); 8.9 swap and stop (Task 3 T7, T8; Task 6 N6; Task 7); 8.10 settings (Task 6 N7); 8.11 throttle (class L is mail-1a's; Task 2 C4, Task 6 N3, N8); 8.12 logs (Task 6 N5, ruling 18); 8.13 dev and test-server (Task 8); 8.14 security rules (Tasks 2-6); 8.15 tests 1-13 (F1-F9, T2, D2-D3, D10, D4-D7, D5, B1/D11, D9, C3-C4 and N8, W1-W3, N1, N5, T13/T15); section 12 changes and 14.3 (Task 9); packages-4 lines 1034-1035 (Task 4 R4).
- **Placeholders:** none. One helper is named by what it does (the gate of a held call).
- **mail-1a:** Tasks 1-3 extend mail-1a's `ferrobase-listen` (ruling 1); the caps, class L, the accept loop, the binds and the `Plain` mode are mail-1a's (rulings 3, 12, 19, 22); facts M1-M8 are checked against the merged code before Task 1.
- **Type consistency:** `NextFrame` is defined once in `ferrobase-listen` and used by `ferrobase-js` (Task 5 adds the dependency `ferrobase-js` → `ferrobase-listen`; `ferrobase-listen` does not depend on `ferrobase-js`). `ListenerEntry`, `ListenerSlot`, `ConnIdentity`, `ListenerAuth`, `JsListeners`, `LiveListenerCalls` are the same in each task.
- **Review Focus:** each line has its tests (F1-F8; D5, D6; B1, B2, D11; W1-W3; R4, N1; N8, C3, C4).
