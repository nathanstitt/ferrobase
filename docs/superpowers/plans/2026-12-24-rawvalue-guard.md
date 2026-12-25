# Plan: rawvalue-guard — one JSON parse boundary that refuses the serde_json token keys

Lane: rawvalue-guard (security fix). Worktree `/Users/nas/code/ferrobase-rawvalue-guard`, branch `ferrobase-rawvalue-guard`
from origin/main 02320e188. No spec document: the binding authority is the coordinator's order of 2026-12-24 (steps 1-5)
and its approval of items 1-4 with answers (a), (b) and the coordination rules below.

## Problem (measured, red commit ce7d46d06)

serde_json 1.0.154 is built with `raw_value` (feature unification: axum 0.8.9 `json`, swc_sourcemap 10.0.5 as a hard
dependency through swc_common <- ferrobase-build) and `arbitrary_precision` (our own workspace feature). A parse into
`serde_json::Value` (directly, or a `Value` field of a derived type, also through serde's Content buffer of an internally
tagged enum, also `serde_json::from_value` of a `Value`) treats an object whose first key is
`$serde_json::private::RawValue` as a raw value: its string is parsed again with a new depth limit of 128 (depth 2143 in
529 KB measured), and the object is replaced by the inner JSON. A first key `$serde_json::private::Number` replaces the
object by a number. Measured red: `POST call/x` and a sync write frame accept the nested form; a sync write stores
`{"a":1}` for `{"$serde_json::private::RawValue":"{\"a\":1}"}`.

## Design (approved)

A new crate `crates/ferrobase-json` (lib `ferrobase_json`), below every other crate (dependencies: `serde`,
`serde_json` only). It is the one JSON parse boundary of the workspace. g118's plan calls it "the untrusted_json API".

```rust
/// The keys that serde_json reads as its own markers when `raw_value` / `arbitrary_precision` are on.
pub const TOKEN_KEYS: [&str; 2] = ["$serde_json::private::RawValue", "$serde_json::private::Number"];

pub fn from_str<'a, T: serde::Deserialize<'a>>(text: &'a str) -> Result<T, serde_json::Error>;
pub fn from_slice<'a, T: serde::Deserialize<'a>>(bytes: &'a [u8]) -> Result<T, serde_json::Error>;
/// Reads all of `reader`, then `from_slice` (owned result).
pub fn from_reader<R: std::io::Read, T: serde::de::DeserializeOwned>(reader: R) -> Result<T, serde_json::Error>;
/// `check_value`, then `serde_json::from_value`.
pub fn from_value<T: serde::de::DeserializeOwned>(value: serde_json::Value) -> Result<T, serde_json::Error>;
/// Refuses JSON text with a token key anywhere (an object key, after JSON string decoding). For a site that drives its
/// own `serde_json::Deserializer`.
pub fn check_text(bytes: &[u8]) -> Result<(), serde_json::Error>;
/// Refuses a `Value` with a token key in any object, at any depth (a loop with a heap stack, no recursion).
pub fn check_value(value: &serde_json::Value) -> Result<(), serde_json::Error>;
```

- The functions are drop-in replacements of the serde_json functions of the same name: same generics, same error type,
  so each site changes only its path and keeps its error mapping (HTTP `400 invalid_request`, sync `invalid_message`,
  auth `invalid_request`, and so on). Ruling RV3.
- `check_text` is one pass over the bytes with no recursion: at each `"` it finds the end of the string (a `\` skips the
  next byte), then skips JSON whitespace (space, tab, LF, CR); when the next byte is `:`, the string is a key. A key with
  no `\` is compared byte for byte with each token; a key with a `\` whose raw length is at most `6 * 32 + 2` is decoded
  with `serde_json::from_slice::<String>` and compared (an escaped `$` or letter must not pass); a longer key cannot
  decode to a token. Input that is not valid JSON may give any answer from `check_text`; the parse after it refuses it.
- The refusal error is `serde::de::Error::custom("the JSON has a key that is reserved: <the key, JSON-quoted>")`. It names
  only the fixed token, never input text.
- serde_json's depth limit of 128 stays as it is; with no token key accepted, nothing parses a second time, so 128 is
  again the limit of every parse.

### Coordination rules (coordinator, binding)

1. Lane g118 owns `Value::from_stored` and the stored-json read path. Do NOT edit these production parse sites:
   `crates/ferrobase-data/src/{scalar.rs, capture.rs, audit.rs, write_key.rs}`, the stored-row reads in
   `crates/ferrobase-data/src/database.rs` (`read_row`, `stored_answer_records`, any parse of a stored json text),
   `crates/ferrobase-migrate/src/{decisions.rs, sql.rs}`, `crates/ferrobase-pkg-mailproto/src/http/parts.rs`. They go on
   the lint allowlist with the reason `g118 adopts`. g118 moves them after this PR merges.
2. Lane g123 edits `crates/ferrobase-data/src/server_read.rs` and the find/get paths. At those sites change only the parse
   call (path swap). Merge origin/main into the branch often (one merge commit each, both sides kept; never rebase).

## Global constraints (every task)

- Lane brief `/Users/nas/code/ferrobase-control/lane-brief.md` binds. Builds and tests only through
  `/Users/nas/code/vendor/bin/buri-run /Users/nas/code/ferrobase-rawvalue-guard -- <cmd>` with `CARGO_BUILD_JOBS=16`,
  every command in the foreground (Bash timeout 600000), never run_in_background. Locally run only the task's own new or
  changed tests (red, then green), `cargo fmt --all --check`, and `cargo clippy` on the changed crates
  (`cargo clippy --workspace --all-targets -- -D warnings` before a push when a shared type or many crates change).
  buri-run copies the tree late: do not edit files while a red run waits; check that the output belongs to the code meant.
- TDD: each new test red on an assertion first; record the first red output in the report. Never rerun for green, never
  bump a timeout, never skip a test, never force serial runs. No sleeps.
- No `unsafe`. No unwrap/expect/unreachable on production paths. No new process-wide state. No SQL text from a variable.
- Edit files only with Edit/Write. Stage named paths only; each commit compiles. No mention of Claude or AI in commits.
- No vendored-code change (vendor/, third-party/). If a fix needs one, stop and report.
- Do not post anything upstream.
- A test that lists keys or files compares sets, not fixed counts.

## Security checklist (every implementer brief carries it; every review checks it)

- Scope: every production site that parses JSON from a client, another host, another process, JS, a stored value written
  by a client, an external service or a CLI argument goes through `ferrobase_json` (except the g118 sites, allowlisted).
  A `Value` that reaches `serde_json::from_value` goes through `ferrobase_json::from_value`.
- Fail closed: a token key anywhere (any depth, escaped spelling, whitespace before `:`) is a refusal, never a silent
  drop, never a fallback to another parse. A key that only looks like a token (extra space, other case, other text) and
  the token as a string VALUE are accepted unchanged.
- Limits: `check_text` and `check_value` use no recursion and no allocation proportional to depth; the decode of an
  escaped key is bounded by the key-length cap. The 128-depth limit of serde_json stays meaningful (a plain body 130
  deep is still refused). Body/frame size limits are unchanged.
- Errors: the refusal message names only the fixed token, never input text. HTTP gives a 400-class answer; a sync frame
  gives `invalid_message` with the frame's id; the connection stays open where it does today for a parse error.
- Threads: no change to which thread parses; nothing new runs on a tokio worker that did not before (the scan is O(n)).
- Durability: stored values are not rewritten; reads of stored json stay with g118.
- Descriptors and temp files: none added.

## Rulings

| # | Ruling | Cost if wrong |
|---|---|---|
| RV1 | `raw_value` cannot leave the product build (swc_sourcemap asks for it unconditionally); refuse the token keys at one parse boundary. Approved. | None: the Number token comes from our own `arbitrary_precision`, so the guard is needed anyway. |
| RV2 | A new crate `ferrobase-json` below all crates holds the boundary. | One more workspace crate. |
| RV3 | Drop-in signatures returning `serde_json::Error`; sites keep their existing error codes (`invalid_request` 400, `invalid_message`), the message says why. No new error code. | If the owner wants a distinct code (for example `reserved_key`), one mapping change per site group. |
| RV4 | A text scan before the parse, not a wrapping Deserializer: under `arbitrary_precision` serde_json itself hands every float to `visit_map` with the Number token as key, so a key-level wrapper cannot tell a client's token key from a real number. | None found; the scan is one pass with no recursion. |
| RV5 | The coordinator's inventory pass (a full read of origin/main 02320e188) is this plan's fact check; no second pass. | A missed site is caught by the lint of Task 5. |
| RV6 | Build and config file reads (developer files) also move to `ferrobase_json`, so the lint allowlist stays short. | A token key in a developer's package.json is refused (harmless). |

## Tasks

### Task 1: the crate `ferrobase-json`

Files: create `crates/ferrobase-json/{Cargo.toml, src/lib.rs}` (workspace member through `crates/*`; `[lints] workspace = true`;
dependencies `serde.workspace`/`serde_json.workspace` as the other crates declare them — check how `ferrobase-data` declares
them). The API and the scan rules are in "Design" above, verbatim.

- [ ] Step 1: write the unit tests first (in `src/lib.rs` `#[cfg(test)] mod tests` or `tests/boundary.rs`), red on an
  assertion (a stub that returns `Ok` for every input gives the red). Cases, each for `from_str`, `from_slice` into
  `serde_json::Value` and into an internally tagged enum with a `Value` field (`#[serde(tag = "t")]`):
  - `{"$serde_json::private::RawValue":"{\"a\":1}"}` refused; `{"$serde_json::private::Number":"12"}` refused.
  - The token as a non-first key (`{"a":1,"$serde_json::private::RawValue":"2"}`) refused; nested 3 deep in arrays and
    objects refused; with whitespace (space, tab, LF, CR) between the key and `:` refused.
  - Escaped spellings refused: `"\u0024serde_json::private::RawValue"`, `"$serde_json::private::Raw\u0056alue"`,
    `"$serde_json::private::Number"` with an escaped `/`-free letter (`\u004e`).
  - Accepted unchanged: `{"$serde_json::private::RawValue ":1}`, `{"$serde_json::private::rawvalue":1}`,
    `{"a":"$serde_json::private::RawValue"}` (token as a value), `["$serde_json::private::Number"]`, a string value
    that holds `\":` text (`{"a":"x\": \"$serde_json::private::Number"}`), floats and big integers (`[1.5, -0.0,
    1e400, 123456789012345678901234567890]`) whose text is kept (arbitrary_precision).
  - A plain array 130 deep is refused by serde_json's limit (the twin of the depth guard); 127 deep parses.
  - `token_nested(17, 126)` (the generator of `crates/ferrobase-sync/tests/protocol.rs`) is refused, and the error
    message contains `$serde_json::private::RawValue` and none of the input's other text.
  - `check_value` refuses a `Value` built in Rust with a token key 1 000 deep (built by a loop; the test must not need
    a deep stack: build and drop it in a loop-safe way, or keep depth where `Value`'s recursive Drop is safe on the test
    thread — measure, then pick); `from_value` refuses it too and accepts a `Value` without one.
  - `from_reader` refuses and accepts as `from_slice`.
  - A borrowed target (`#[derive(Deserialize)] struct B<'a> { #[serde(borrow)] t: &'a str }`) parses with `from_str`.
- [ ] Step 2: implement. No recursion in `check_text`/`check_value`.
- [ ] Step 3: run the crate's tests green, fmt, clippy on the crate. Commit `feat(json): one parse boundary that refuses
  the serde_json token keys`.

### Task 2: the first entry points — HTTP data API, sync frames, auth bodies, control socket, shard control

Sites (path swap to `ferrobase_json`, error mapping kept):
- `crates/ferrobase/src/data_http/{call.rs:46, records.rs:63, records.rs:90, records.rs:96 (from_value), records.rs:104,
  records.rs:131 (from_value), records.rs:176, cursor.rs:36, cursor.rs:45 (from_value), write.rs:89}`,
  `crates/ferrobase/src/push_http.rs:184`, `crates/ferrobase/src/files_http.rs:535`.
- `crates/ferrobase-sync/src/server.rs:2712` and `:4362` (`ClientMessage`). `frame_head`/`hello_protocol`
  (`protocol.rs:409-412`, custom seed with `IgnoredAny`, no `Value`) stay on serde_json and go on the allowlist in Task 5.
- `crates/ferrobase-auth/src/json.rs` `parse_unique`: call `ferrobase_json::check_text` on the input before its own
  `Deserializer`; `guard.rs:250` `T::deserialize(value)` → keep (the value comes from `parse_unique`, already checked);
  `control.rs:1126/1130/431` (`from_value` → `ferrobase_json::from_value`).
- `crates/ferrobase/src/shard/config.rs:164` `body_of`.
- The red tests of ce7d46d06 turn green: `crates/ferrobase/src/data_http/mod.rs`
  `a_call_body_nested_through_the_raw_value_token_is_invalid_request`, `a_call_body_with_the_raw_value_token_key_is_invalid_request`;
  `crates/ferrobase-sync/tests/protocol.rs` `a_json_value_nested_through_the_raw_value_token_gets_invalid_message`,
  `a_json_value_with_a_serde_json_token_key_gets_invalid_message` (also checks the Number token and a key that only
  looks similar).
- New tests, red first (before the path swap), one per entry point, each sending `{"$serde_json::private::RawValue":"{\"a\":1}"}`
  in a field that is a `Value` (or the whole body), plus one similar-looking key that is accepted:
  data API `records/query` body (`order_by`) and `write` body (row field) → 400 `invalid_request`; a client cursor that
  decodes to a token object → 400; an auth JSON body route with a `Value` field (`admin_routes.rs` `DeleteBody.options`)
  or, if none is reachable in a unit harness, `parse_unique` itself plus one `JsonBody` route → 400 `invalid_request`;
  a control socket line whose `args` holds the token → the control error answer; a shard control body `args` → the
  shard's 400 answer. Use the existing test harness of each crate (look for the nearest existing test of the same
  route). Name each test for its behaviour.
- Commit per group (data API + push + files; sync; auth + control; shard), each compiling.

### Task 3: the JS boundary

Sites in `crates/ferrobase-js/src/`: `primitives.rs:599` (`parse`), `:735`, `:1521`, `:470` (from_value), `:407`
(`condition_from_str(value.to_string())` — the `Value` was checked on its way in; keep, note in report), `rpc.rs:286`,
`route_call.rs:435`, `side.rs:611`, `side.rs:660` (`request_json`), `listener_call.rs:271`, `:462`, `lease.rs:606`,
`:615`, `tokens.rs:191`, `:230`, `auth_delete.rs:99`, `:118`, `auth_events.rs:110`, `files.rs:50`, `mail.rs:152`, `:174`,
`push.rs:136`, `:202`, `package_sessions.rs:379`, `:440`, `seed.rs:248`, `convert.rs:287`, `web_crypto.rs:357`,
`pages.rs:206`, `jobs.rs:710`, `table.rs:778`, `:1039`, `:1195`, `listeners.rs:131`, and every other production
`serde_json::from_*` in the crate. `convert.rs:202` `is_one_json_value` (`IgnoredAny`, recursion limit off, after the
512 scan, no `Value`) stays and goes on the allowlist. Also `crates/ferrobase/src/package_rpc.rs:357, :489, :502` and
`crates/ferrobase/src/server_ops.rs:248`, `crates/ferrobase/src/operation/live.rs:578, :669, :1672` (from_value).

- New tests, red first: (1) a server function that inserts a row whose json field is
  `{"$serde_json::private::RawValue":"{\"a\":1}"}` built in JS is refused with the error the db call gives for a bad
  request today (find the error that `primitives::parse` failure gives), and the row is not stored; (2) an rpc result
  holding the token reaches the caller as the call error of an unreadable result (whatever `rpc.rs:286` failure gives
  today), not as `{"a":1}`. Use the existing fixture harness of `crates/ferrobase-js/tests/` or `crates/ferrobase/tests/rpc.rs`
  — the cheapest one that runs JS. A key that only looks similar is stored unchanged.
- Commit.

### Task 4: every other production parse site

All remaining production `serde_json::from_str/from_slice/from_reader/from_value` and `.parse::<Value>()` in `crates/*/src`
(not `#[cfg(test)]` modules, not `tests/`), except the g118 sites and the custom-seed sites named in Task 5. From the
inventory: `ferrobase-router` (`privileged.rs:968, :1023`, `engine.rs:470`, `builds.rs:277`, `admin.rs:900, :956`,
`supervise/client.rs:281, :283`, `front/mod.rs:266`, `supervise/child.rs:380`, `helper/mod.rs:640`, `packages.rs:407`),
`ferrobase-auth` (oidc `client.rs:203`, `id_token.rs:89`, `flow.rs:269, :785`, `providers.rs:493, :627`, `discovery.rs:70,
:151`, `token.rs:97`, `sessions.rs:1081`, `settings.rs:893, :960`, audit detail `account.rs:382`, `events_read.rs:353`,
`ops.rs:2195`, control client `control.rs:1296`), `ferrobase-push` (`apns.rs:311`, `fcm.rs:77, :346, :404`,
`pusher.rs:221`), `ferrobase-packages`, `ferrobase-remote`, `ferrobase` CLI and operation/build/config files,
`ferrobase-data` files other than the g118 ones (for example `audit_read.rs:568`, `package_ops.rs:239`,
`package_lock.rs:24`, `schema.rs:1385, :1396`, `users_fields.rs`, `grants.rs:73`, `kv.rs:169`, `jobs`, `order.rs:55`),
`ferrobase-pkg-dav` (`dead_props.rs:61`), `ferrobase-log` (`read.rs:225`), `ferrobase-tls`, `ferrobase-build`,
`ferrobase-migrate` (not `decisions.rs`/`sql.rs`), `ferrobase-backup`, `ferrobase-config`, `ferrobase-convert` (not the
`IgnoredAny`/recursion-off sites), `ferrobase-shard-protocol`, `ferrobase-mail`, `ferrobase-pkg-mailproto` (not
`http/parts.rs`), and any crate the inventory missed (grep finds them). `server_read.rs` and the find/get paths: path swap
only (g123).

- Tests: one red-first test each for the dav dead property store (`dead_props.rs`, a PROPPATCH value with the token) and
  for the router helper/privileged answer (`Sealed.inputs` with the token is refused), plus the remote CLI `--data`
  argument; the other swaps are covered by the boundary crate's tests and the lint.
- Commit per crate group.

### Task 5: the lint

Files: `tools/check-json-boundary.sh`, `tools/check-json-boundary-test.sh`, `.github/workflows/ci.yml` (next to
`tools/check-private-tempdir.sh`, line ~182).

- The check fails when a `.rs` file under `crates/*/src` (not `crates/ferrobase-json/`) has, outside a comment line and
  before its first `#[cfg(test)]` line, any of: `serde_json::from_str`, `serde_json::from_slice`, `serde_json::from_reader`,
  `serde_json::from_value`, `serde_json::Deserializer::from_`, a `use serde_json::` import that names `from_str`,
  `from_slice`, `from_reader`, `from_value` or `Deserializer`, `parse::<serde_json::Value>`, `parse::<Value>` in a file
  that imports `serde_json::Value`, or `axum::Json`/`extract::Json` as an extractor. Files under `crates/*/tests/`,
  `benches/`, `examples/` and the crate `ferrobase-pkg-fbtest` (built only with `test-support`) are not checked; a file
  named `test_support.rs` is not checked.
- The allowlist is in the script, one entry per line: `file|trimmed line text|reason`. Allowed reasons only:
  `g118 adopts` (the g118 sites of rule 1), `custom visitor, no Value` (`frame_head` and the `IgnoredAny` scans of
  convert / js convert / kv validity), and any other entry with a one-line reason that the task review accepts. Keep it short.
- `tools/check-json-boundary-test.sh` proves the check: a temp tree (0700) with a bad file fails with its path and line,
  a commented line and a `#[cfg(test)]` tail pass, an allowlisted line passes, a changed allowlisted line fails.
- Red first: run the check before the allowlist is complete and record the sites it lists; the final run passes.
- Commit.

### Task 6: finish

- Merge origin/main (rule 2), fmt, `cargo clippy --workspace --all-targets -- -D warnings`, push, PR (short description,
  no attribution), CI green, merge with a merge commit. Ledger copy, worktree removal, build folder deletion per the brief.
