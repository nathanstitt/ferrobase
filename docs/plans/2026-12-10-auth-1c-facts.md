# Part 1c (auth): the facts

This file belongs to `docs/plans/2026-12-10-auth-1c.md`. Part A holds the facts that were checked before the plan was written. Part B holds the facts that Task 1 of the plan must check on the branch `auth-1c`, before any change of behaviour. Task 1 writes each answer below its item and commits the file. A later task that reads an item names it (for example "fact B4").

A fact that turns out different from what the plan assumes is not a reason to guess: the implementer of Task 1 writes the answer, and reports the tasks that the answer changes.

## Part A. Checked on 2026-12-10

### A1. Crate versions (crates.io, newest stable)

| Crate | Version | Note |
|---|---|---|
| `argon2` | 0.6.0 | Needs `password-hash` 0.6; minimum Rust 1.85 |
| `ed25519-dalek` | 3.0.0 | Features `pkcs8`, `zeroize`, `rand_core`; minimum Rust 1.85 |
| `hkdf` | 0.13.0 | Needs `digest` 0.11 |
| `hmac` | 0.13.0 | Needs `digest` 0.11 |
| `sha1` | 0.11.0 | `Cargo.lock` has 0.10.7 through a dependency |
| `sha2` | 0.11.3 | The workspace pins `sha2 = "0.10"` (`Cargo.toml`) |
| `chacha20poly1305` | 0.11.0 | `XChaCha20Poly1305` |
| `subtle` | 2.6.1 | |
| `zeroize` | 1.9.2 | |
| `getrandom` | 0.4.4 | `Cargo.lock` has 0.2.17, 0.3.4 and 0.4.3 |
| `data-encoding` | 2.11.1 | In `Cargo.lock` |
| `unicode-normalization` | 0.1.26 | |
| `ipnet` | 2.12.3 | |
| `url` | 2.5.9 | In `Cargo.lock` |
| `reqwest` | 0.13.5 | Feature `rustls` brings `aws-lc-rs`; features `json`, `form`; minimum Rust 1.85 |
| `jsonwebtoken` | 12.0.0 | Feature `rust_crypto` (`rsa` 0.10, `p256` 0.14, `p384` 0.14, `ed25519-dalek` 3); default feature `use_pem`; minimum Rust 1.88 |
| `expo-secure-store` (npm) | 58.0.4 | |

Not used: `openidconnect` 4.1.0, `totp-rs` 6.0.0, `rand`.

### A2. Numbers of external sources

Section 29 of the spec has the table. In short: OWASP Argon2id `m=19456, t=2, p=1` is correct; ASVS 5.0 6.2.1 (8, and 15 recommended), 6.2.9 (64), 6.5.4 (20 bits), 6.5.5 (10 minutes; TOTP 30 s), 6.5.2 (a password hash below 112 bits); RFC 6238 5.2 (one step of network delay; one use); RFC 9700 2.1.1, 2.2.2, 4.14.2; RFC 8252 5, 7.1, 8.4, 8.12. Not checked: NIST SP 800-63B; the last 24 665 characters of the RFC 9700 text.

### A3. Places in the code (the branch `auth-1c` at commit `31bd684`)

| Fact | Where |
|---|---|
| `PROTOCOL_VERSION` and `MIN_PROTOCOL_VERSION` are 5 | `crates/ferrobase-sync/src/protocol.rs:11,17` |
| `ClientMessage::Hello` has `protocol`, `user_id`, `bundle_id`, `schema_version`, `resume`; the enum has `deny_unknown_fields` | `protocol.rs:21-44` |
| The close codes: 4001 `CLOSE_UNSUPPORTED_PROTOCOL`, 1009, 1013 `CLOSE_TRY_AGAIN`, 4000 `CLOSE_IDLE`, 4002 `CLOSE_UNKNOWN_USER` | `crates/ferrobase-sync/src/server.rs:88-105` |
| `SESSION_TAG` is `ferrobase-session-1`; `session_fingerprint(database_id, schema_version, &User)` | `server.rs:107-125` |
| The upgrade checks `Origin` with `origin_allowed` and `hub.allowed_origins` | `server.rs:682-713`, `:774` |
| `hello(protocol, user_id, resume)` and `find_user` | `server.rs:1639-1712`, `:1344-1372` |
| `Database::with_writer`, `write`, `write_keyed`, `seq`, `database_id`, `trim_now` | `crates/ferrobase-data/src/database.rs:2239`, `:3032`, `:3057`, `:3076`, `:3087`, `:3127` |
| The writer and the readers open with `PRAGMA foreign_keys = ON` | `database.rs:1438`, `:1486` |
| `lock_data_dir(data)` takes the data-directory lock | `crates/ferrobase/src/lib.rs:145`; users: `lib.rs:283`, `data_command.rs:28`, `migrate.rs:493` |
| `serve` has `--app`, `--data`, `--port`, `--insecure-dev-auth`, `--dev-user`, `--allow-origin`, `--prebuilt` | `crates/ferrobase/src/main.rs:143-200` |
| The router is `/ws` and the static site as the fallback | `crates/ferrobase/src/http.rs:13-18` |
| Each static answer has `nosniff`; there is no CSP | `crates/ferrobase/src/static_files.rs:151-233` |
| Core migrations: `0001_users.sql`, `0002_role.sql`, `0003_seq.sql` | `crates/ferrobase/core/migrations/` |
| `core.users` has one field (`role`) and the read rule "the own row"; `formatVersion` is 4 | `client/src/schema.ts:1166-1176`, `:64`, `:1131` |
| The client sends `userId` in `hello`; it stops at `unknown_user` and `unsupported_protocol` | `client/src/connection.ts:211`, `:1072-1073`, `:1100-1113`, `:1475` |
| The test client of the sync crate: `Client::connect(port, user)`, `connect_raw`, `connect_with_protocol`, `connect_resuming`; `TestServer::add_users`, `add_user_with_role`; `TestClock` | `crates/ferrobase-sync/src/test_support.rs:75-110`, `:956-997` |
| The filter spelling of a user value: `{"_user": "id"}` as an operand, `{"_user": {"role": {"_eq": "admin"}}}` as a condition | `docs/specs/2026-12-04-sync-2b-keys-and-filter-spelling-design.md`, section 5 |
| Three unmerged lanes each set protocol version 6 | The coordinator's statement; see fact B1 |

## Part B. To check in Task 1

Each item: the question, how to find the answer, and the tasks that read it.

**B1. The protocol version.** Which version does `main` serve when Task 9 starts? Read `PROTOCOL_VERSION` on `origin/main` (`git fetch`, then `git show origin/main:crates/ferrobase-sync/src/protocol.rs`). 1c takes that number plus 1. Read by: Task 9, Task 11.
Answer:

**B2. `sha2` 0.11.** Does the workspace build and pass with `sha2 = "0.11"`? List each call that does not compile (`rg -n "sha2::|Sha256" crates`). Does a dependency still bring 0.10 (`cargo tree -d -i sha2`)? Read by: Task 2.
Answer:

**B3. The crates on the three targets.** Do `argon2` 0.6.0, `ed25519-dalek` 3.0.0, `hkdf`, `hmac`, `chacha20poly1305` 0.11.0 build on macOS arm64 and on Linux x64 (brokkr) with the pinned toolchain (`rust-toolchain.toml`)? Record the size of the release binary before the change. Read by: Task 2, Task 24.
Answer:

**B4. The cost of one Argon2id hash.** Time and peak memory of one hash with `m=19456, t=2, p=1` on brokkr and on the Mac, release build (a small bench program in `crates/ferrobase-auth/examples/hash_cost.rs`; the number goes here, not into a test). Read by: Task 6, Task 16, Task 24.
Answer:

**B5. How a commit reaches the hub.** What does the hub get for a commit (`Options.on_commit`; the type of a captured change)? Does it hold the old and the new row of a `users` change, so that the hub can see that `role` or `disabled` changed, and a delete? Read by: Task 10.
Answer:

**B6. The write batch of the writer.** Which function of `database.rs` runs a batch (the rule check, the field write rules, the type check, the hook, the stamping pass)? Where does a batch with no rule check fit, and how can a closure run SQL on `_` tables in the same transaction? Does the capture ignore each table whose name starts with `_`? Read by: Task 4.
Answer:

**B7. Hand-written core migrations.** Does the migration runner accept a core migration that makes only `_` tables (the checksum ledger, the shape check after the migrations, `migrate check`)? Does the generator leave `_` tables alone at the next `migrate generate`? Read by: Task 4.
Answer:

**B8. The core schema on the server.** How does the server get the core schema (`crates/ferrobase/src/core_package.rs`, `schema.rs`): does it evaluate the client package's `coreSchema`? Where can a `managerRoles` list enter, and is the compiled core schema in the schema version? Read by: Task 4.
Answer:

**B9. Inline scripts of the web build.** Does `index.html` of `ferrobase build` (part 5a) hold an inline `<script>` or an inline event handler? Build the example app and read the file. If yes: which, and can the build give its SHA-256 for the policy? Read by: Task 5.
Answer:

**B10. Dot paths of the static site.** What does the static site answer for `GET /.env` and `GET /x/.env` today (a file, 404, or the SPA fallback)? Does the build copy a `.env` of the app directory or of `public/` into the output? Read by: Task 3, Task 5.
Answer:

**B11. `package.json` of the app.** Which code reads the key `"ferrobase"` of the app's `package.json` today (`rg -n '"ferrobase"' crates`)? Is there one reader to extend, or one for each key? Read by: Task 3.
Answer:

**B12. The data-directory lock.** What kind of lock does `lock_data_dir` take (a file lock; advisory)? Can a second process find out, without blocking, that the lock is held? Read by: Task 8.
Answer:

**B13. Unix sockets.** Does `tokio::net::UnixListener` set the mode of the socket file, or must the code set it after `bind` (and is there a moment when the file has a wider mode)? Does `UnixStream::peer_cred()` give the uid on macOS and on Linux? Is the path `<data>/control.sock` below the length limit of `sun_path` (104 bytes on macOS, 108 on Linux) for the temporary directories of the tests? Read by: Task 8.
Answer:

**B14. Cookies on `http://localhost`.** Do Chromium, Firefox and WebKit of Playwright accept `Set-Cookie: __Host-fb_refresh=…; Path=/; Secure; HttpOnly; SameSite=Strict` from `http://localhost:<port>` and from `http://127.0.0.1:<port>`? Does real Safari on the Mac? Read by: Task 7, Task 12.
Answer:

**B15. `navigator.locks` and `Linking`.** Is `navigator.locks` in the three Playwright browsers? Does React Native's `Linking.openURL` open the system browser on the iOS simulator and the Android emulator, and does a deep link with a fragment (`scheme:/path#code=x`) reach the app whole? Read by: Task 11, Task 23.
Answer:

**B16. The tests that send `userId`.** Count the places: `rg -c "userId|user_id|dev-user|insecure-dev-auth" crates client e2e e2e-native example tools`. List the files. Read by: Task 9, Task 11, Task 12.
Answer:

**B17. `expo-secure-store` and the native module set.** Where is the fixed native module set of part 5b stated (the fixture app `e2e-native/fixture/package.json`, a doc)? Which file gets the new module, and does the fingerprint of the fixture change? Read by: Task 12.
Answer:

**B18. The provider crates.** Do `reqwest` 0.13.5 (`default-features = false`, features `rustls`, `json`, `form`) and `jsonwebtoken` 12.0.0 (`default-features = false`, feature `rust_crypto`) build on the three targets? What does each add to the release binary, and does `aws-lc-rs` need a tool that brokkr or CI lacks (cmake, a C compiler, NASM)? Does `jsonwebtoken` 12 read a JWK set and verify RS256, PS256, ES256 and EdDSA with `rust_crypto`? Read by: Task 22.
Answer:

**B19. The memory of the server at rest.** Peak resident memory of `ferrobase serve` with the example app, at rest and with 100 open sockets, before 1c (on brokkr). Read by: Task 24.
Answer:
