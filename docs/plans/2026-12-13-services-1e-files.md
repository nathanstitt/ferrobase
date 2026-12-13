# Services Part 1e-2: Files Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A record field of the type `file` holds the id of an uploaded file; the server keeps the bytes as content-addressed blobs on the local disk, gives them back with the read rules of the record that holds them (by bearer, by signed URL, or with no check for a `public` field), deletes what no record holds, and gives server code the primitive `files`.

**Architecture:** The data core gets the field type `file`, three private tables (`_files`, `_file_refs`, `_file_trash`), the attach check in the write path, a settle step at each commit that follows the change capture (so cascades and raw SQL keep the references true), and a `Files` service (`ferrobase_data::files`) that holds the local blob store, the uploads, the signatures of URLs and the trim. The data core never sees auth: the MAC key of URLs comes in through the trait `FileUrlKey`, which the binary gives from the sub-key `ferrobase/1/sign/file-url` of 1c. The binary gets the keys `files.*`, the HTTP routes `/api/files`, `/api/files/sign` and `/api/files/{id}`, and the hourly trim; `ferrobase-js` gets the side requests `files.put`, `files.get`, `files.url` and `files.delete`.

**Tech Stack:** Rust (edition 2024, workspace `rust-version` 1.97), `rusqlite` 0.37, `tokio` (`fs`, `sync`), `sha2` 0.11, `hmac` through the auth crate, `infer` =0.22.0 (new workspace line), `percent-encoding` =2.3.2 (new workspace line), `data-encoding`, `axum`, `bytes`; TypeScript (`client/src/schema.ts`, vitest); the JS of `ferrobase:server`.

**Spec:** `docs/specs/2026-12-12-services-1e-design.md`, section 6 (binding; an executor reads sections 3, 6, 12 and 13, items 4 to 7 of section 13 are decided). Section 4 of the spec says that 1e-2 needs 3b for the server-code `files` API; 3b is merged into `main`, so this plan builds it. Facts: `docs/plans/2026-12-13-services-1e-files-facts.md` (cited as "fact F<n>" and "fact B<n>"). The model of form: `docs/plans/2026-12-12-services-1e-config.md`.

## Rulings of this plan

Format: `Ruling: <what> — <why> — <cost if wrong>`. Spec rulings 15 to 19 apply; these add the details of the plan.

1. Ruling: the type is `FieldType::File(FileOptions)` with `FileOptions { public: bool, max_bytes: Option<u64>, types: Vec<String>, thumbs: Vec<String> }`; the builder always writes the four keys `public`, `maxBytes` (an integer or null), `types` and `thumbs` (arrays, empty for none), and Rust needs each of them — one shape, as for `search`; a missing key is a defect of the builder, not a default — none.
2. Ruling: `thumbs` is read, checked (at most 4 texts `<w>x<h>`, each 0 to 2048, not both 0, no duplicate) and kept in 1e-2, and nothing serves a thumbnail until 1e-5 — the compiled format goes up one time, not two — a check of 1e-5 that needs another form of `thumbs` is a second format change.
3. Ruling: an entry of `types` is a lower-case `type/subtype` or `type/*` — a field for "any image" is the common case — none.
4. Ruling: the column of a `file` field is `TEXT` with the check `length(<column>) = 26` (a ULID) and no foreign key; `ferrobase-migrate` reads that check back as the kind `file`, so a change between `text` and `file` is a change of kind (fact B6) — a migration must not turn text values into file ids with no reference — a check that a later SQLite prints in another form needs the reader of `Kind::of` to follow it.
5. Ruling: a `file` field acts as a `relation` field for the rules, the order, the aggregates and the type checks of a filter (an equality kind of the text class); it cannot be expanded, cannot be a key field (`keys.rs`), cannot be searched, and has no default — a file id has no order of meaning, and nothing points from it to a collection — none.
6. Ruling: a value of a `file` field is null or a ULID text (`is_ulid`, fact F9); any other text is `invalid_row` before any read of `_files` — a path or a hash can never come from a field value — none.
7. Ruling: the attach is in `apply`, after the `before` hooks and next to `check_relations`, with the authority of the op: for each `file` field whose new value is a file id that differs from the stored value, it checks the file and writes the `_file_refs` row. A hook that sets a file field is checked with the authority of the op too — the check must see the final row; a hook is full-trust code but acts for the op's user here — a hook that wants to attach another user's file must write with full authority.
8. Ruling: the settle runs in `finish_batch` before the stamp, from the change capture of the batch (fact F16): a file that leaves its last place loses its `_file_refs` row and its `_files` row, and its hash goes to `_file_trash`; a file that comes into a place must have the `_file_refs` row that the attach wrote, else the batch fails (`invalid_row`, "a file field is set only by a record write"). It covers record writes, cascades, set-null actions, hooks, explicit transactions and raw SQL in one place — one rule for each write path, which no path can skip — a commit with many changed rows of file collections reads the capture one more time.
9. Ruling: raw SQL of server code can clear a `file` field and delete its rows (the settle frees the files), and cannot set a file id (refused at the commit) — the owner and type checks need a record write — server code that wants to attach writes a record.
10. Ruling: a file is never attached two times. A file that leaves its place (a clear, a change, a delete of its record) loses its row at once; its blob goes at the next sweep — spec 6.1 says this for a delete; a clear is the same loss — an app that moves a file between records uploads it again (the blob is kept by its hash while another row names it).
11. Ruling: one refusal covers "no file with this id", "a file of another user" and "a file that is attached": `invalid_row`, field `<field>`, message `field "<field>": no file with this id can be attached here`. Only the owner, after the owner check, gets the messages of `maxBytes` and `types` — an id of another user must look like no id (spec 6.3) — a user who attaches his own attached file gets the general message.
12. Ruling: a write with full authority (`Authority::Full`: server code, `ctx.admin.db`) attaches any unattached file; a write for a user attaches only that user's files (spec 6.1) — none.
13. Ruling: the blob sweep uses the table `_file_trash (hash, at)` and a set of the hashes of the uploads in flight. Each delete of a `_files` row puts its hash in the trash; an upload puts its hash in the trash (its intent) before the rename. The sweep deletes a blob only when no row names its hash and no upload of it runs, and removes the trash row after the blob — a crash between the rename and the row leaves a trash row, so the blob goes at the next sweep; no sweep reads the whole blob tree — a third private table.
14. Ruling: an upload is written to `<data>/files/tmp/<random>`, not to the directory of the blob (spec 6.1 says "the same directory"): the hash, and so the directory, is known only at the end. `tmp/` is on the same file system, so the rename is atomic; the parent directory is synced after the rename; `tmp/` is emptied at each open of the service. Directories have mode 0700, blobs 0600 — the result of spec 6.1 (no torn blob, no row with no blob) stays — none.
15. Ruling: the stored type is the type that `infer` finds in the first bytes; else the `Content-Type` of the client, when it is a `type/subtype` of token characters (parameters dropped, lower case); else `application/octet-stream`. A download is `inline` only for `image/*` other than `image/svg+xml`, `application/pdf`, `audio/*`, `video/*` and `text/plain`; each other type, HTML, SVG and XML included, is an `attachment` (spec 6.3) — a client cannot make an attachment inline by its claim, because the list decides and `nosniff` holds the type — a file of a rare type is a download.
16. Ruling: the name is the percent-decoded `X-File-Name` (UTF-8, 1 to 255 bytes, no control character); a missing header gives `file`; `Content-Disposition` carries it as `filename*=UTF-8''<percent-encoded>` and an ASCII `filename` with each other byte as `_` — RFC 6266 — none.
17. Ruling: a signed URL is `<origin>/api/files/<id>?exp=<ms>&sig=<mac>`: `exp` is the end in milliseconds as decimal text with no sign and no leading zero, `sig` is base64url with no padding of the 32 bytes of `MacKey::mac(&[id, exp text])` (fact F22). The MAC is checked (with `mac_eq`) before any read of the database; an `exp` text that is not canonical is a bad signature. An end that is past is `403 url_expired`; each other fault is `403 invalid_signature` — one text for one end, and no read for a forged URL — a URL cannot be revoked before its end (spec ruling 18).
18. Ruling: a URL is absolute, with the public origin of the auth settings (`Auth::settings().public_origin()`), which `Files::open` takes — `<img src>` of a native app needs a host — a server behind two hosts gives URLs of one.
19. Ruling: who may read a file by bearer: an unattached file, its owner only; an attached file, a caller for whom `query_ids` (fact F8) gives the record with the field, and the field holds the id. Each other case, also no bearer and no signature for a file that is not public, is `404 not_found` (spec 6.3) — the rules stay the one access model (spec ruling 15) — none.
20. Ruling: `Cache-Control` is `private, no-cache` for a bearer download, `private, max-age=<seconds to the end>` for a signed URL, and `public, max-age=31536000, immutable` for a public file (spec 6.1); the `ETag` is `"<hash>"` and `If-None-Match` with it gives 304; one byte range is served (206), a request of more ranges gets the whole file (200), a range out of the file is 416 with `Content-Range: bytes */<size>` — RFC 9110 lets a server ignore multiple ranges — a client that asks two ranges gets all bytes.
21. Ruling: `POST /api/files/sign` takes `{"ids": [<id>, …]}` (1 to 100 ids) and answers `{"urls": {"<id>": "<url>"}, "expiresAt": <ms>}`; an id that the caller cannot read is left out; a public file gets its URL with no signature; it needs the scope `read` — one request for a screen of images — none.
22. Ruling: `POST /api/files` answers 200 with `{id, size, type, name}`; a body over `files.maxUploadMb` is `413 too_large` with `limit` (bytes) — at once for a `Content-Length` over it, else when the stream passes it; a full set of slots is `429 too_many_uploads` with `Retry-After: 1`; 30 s with no frame cuts the upload (`408 upload_idle`, on the clock of the service); it needs a bearer with the scope `write` — none.
23. Ruling: the spec's `files.uploads` ("8 at one time for each user, 64 in all") is two keys, `files.uploads` (64) and `files.uploadsPerUser` (8); the other keys are `files.maxUploadMb` (100), `files.urlMinutes` (60), `files.unattachedHours` (24); each is `Place::Deployment` with no flag; `dev` uses the defaults and ignores their env names — one key, one value — an operator sets two keys.
24. Ruling: the `Files` service is in `ferrobase-data` (`ferrobase_data::files`), because the binary and `ferrobase-js` both use it; the 1e-5 trait `BlobStore` takes the method names of `LocalBlobs` (`put`, `open`, `delete`, `exists`) — no trait with one implementation now — 1e-5 extracts the trait.
25. Ruling: `files.*` of server code are side requests with full authority; each is `unavailable_here` at the load, in a guard, a hook, a migration step and in a transaction (the rule of `checkTimers`, fact F32): each waits on the writer and the disk. `files.put(body, {name, type})` answers `{id, size, type, name, createdAt}` (owner null); `files.get(id)` answers `{file, body}` with `body` a `ReadableStream`; `files.url(id, {minutes})` takes 1 to 10 080 minutes (default `files.urlMinutes`); `files.delete(id)` gives `true`, `conflict` for an attached file and `not_found` for no file — the names of spec 6.1, with shapes that a route can pass on — none.
26. Ruling: the trim runs one time each hour on the clock of the database in `serve` and `dev`: it deletes each unattached row older than `files.unattachedHours` (its hash to the trash) and then sweeps the trash. At the start, after the migrations, the server sweeps the references (Task 4: a reference whose collection or field is no longer a `file` field, or whose record no longer holds the file, goes with its file; `public` follows the field) and then the trash — a migration or a data step can drop a column — none.

## For the owner

These decisions are hard to reverse and the spec does not settle them. Each is decided above; the owner can veto.

1. Ruling 1 to 3: the compiled form of a `file` field (the keys `public`, `maxBytes`, `types`, `thumbs`, always written; `type/*`; `<w>x<h>`), stored in each compiled schema of format 6.
2. Ruling 17 and 18: the wire form of a signed URL (`sig` as base64url of the whole 32-byte MAC, `exp` as canonical decimal milliseconds, the MAC input `[id, exp text]` with the length prefixes of `MacKey`, absolute URLs).
3. Ruling 21 and 22: the HTTP answers (upload 200 `{id, size, type, name}`; sign `{ids}` with at most 100 and `{urls, expiresAt}`; the codes `too_large`, `too_many_uploads`, `upload_idle`, `upload_cut`, `url_expired`, `invalid_signature`).
4. Ruling 23: the key names and env names `files.maxUploadMb`, `files.urlMinutes`, `files.unattachedHours`, `files.uploads`, `files.uploadsPerUser` (`FERROBASE_FILES_*`).
5. Ruling 4, 13 and 14: the stored layout beside spec 6.2 (the table `_file_trash`, the directory `<data>/files/tmp/`, the column check `length(<column>) = 26`).
6. Ruling 25: the answer shapes of `files.put`, `files.get` and `files.url` of server code.

## Global Constraints

- Work in `/Users/nas/code/ferrobase-1e2`, branch `services-1e-files`. Use absolute paths. Never write in `/Users/nas/code/tinycld`, `/Users/nas/code/ferrobase` or another worktree. Start no container.
- Edit files only with the Edit and Write tools (no `sed -i`, no `perl`, no `python`, no shell redirection into a source file).
- Each Cargo command has the environment of the project: `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo …`. Do not set `RUSTFLAGS`. A command below that shows `cargo …` alone runs with this environment.
- **Test first, with the red on an assertion.** Each task writes its failing tests and runs them. The expected failure is an assertion that fails, not only a compile error: when a new name does not exist yet, the task first adds the name with a body that gives a wrong answer (an empty value, an error, `false` or `None`; `todo!()` is not permitted), sees the assertion fail, and then writes the code.
- **Test rules, for each task.** No test sleeps. No test polls with a deadline. No test asserts an upper bound on elapsed time. The one permitted time bound is `HANG_GUARD` (a wait that fails the test after 60 s, on a failure path only; fact F4). A test waits on an event: a channel message, a watch value, an answer, a process exit, a ready line. Time moves only on a `TestClock` that the test moves. No random test: no proptest and no random input; ids that a test makes are `test_id("name")`, and bytes are fixed texts. No test picks a free port and gives it to another process. Each task states these rules again in its line "Test rules".
- A check that passes because a step did not run is a failed check. A test that reads a list asserts that it is not empty. A test of "X never happens" has a twin that sees X happen without the fault.
- A failing check is fixed at its root cause. Never get a pass by a second run, a larger time bound, a serial run or a skip. Do not ask if a failure is older than the task.
- No `unwrap()`, no `expect()` and no `#[allow]` on a production path (tests may use them). No `unsafe`: the workspace has `unsafe_code = "forbid"`. Each public item has a doc comment.
- **SQL text is never built from a variable.** Each value is bound. The SQL of `_files`, `_file_refs` and `_file_trash` is constant text. An identifier of a collection table or column comes only from the validated schema, through the helpers that do so today (`read_row`, `check_relations`, fact F13); no task builds such text in a new way.
- **A blob path is built only from 64 lower-case hex characters** (`LocalBlobs::path_of`); no path comes from a name, a type, an id or a header.
- **Every JS→Rust request is built from null-prototype objects**: a side request with `sideRequest` (fact F31), a database request through `ask` (`safeCopy`). No request object of the `files` primitive is a plain object literal.
- A log line, a span, an error message, a `Debug` text and an answer never hold the bytes of a file, a signature or a key; they hold ids, hashes, sizes, types and codes. The name of a file is not logged.
- No backward compatibility and no upgrade path: the product is not live. Replace a format outright.
- **The last commands of each task, and each must pass:** `cargo test` for the crates and test targets that the task touched (named in its last step; never the whole workspace); `CARGO_HOME=$HOME/code/vendor/cargo cargo fmt --all --check`; `cargo clippy --workspace --all-targets -- -D warnings`; `cargo clippy --workspace --all-targets --features ferrobase-js/test-support,ferrobase/test-support,ferrobase-auth/test-support,ferrobase-config/test-support -- -D warnings`; `CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --lib --bins -- -D warnings`. A task that changed `client/` also runs `pnpm --dir client typecheck` and its vitest file (fact F5).
- **Full suites only at the end of the plan and in CI** (Task 13). A task runs its targeted tests.
- Documents, comments, messages and commit messages use ASD-STE100 Simplified Technical English.
- A commit message names no AI tool. One commit for each task at least. Do not push. An implementer dispatches no subagent.
- **Security review.** A task marked **[Security]** is reviewed (on the strongest model) after the task and before the next task starts. The implementer lists in the commit message body each check of the task that stops an attack, with the test that holds it.
- A task that finds an interface of an earlier task wrong stops and reports. It does not change the interface alone.

## Review Focus

1. **A record write that sets a file field to a file of another user, to an attached file, or to an id with no row.** The three answers are the same `invalid_row` with the same message; no `_file_refs` row is written. [Task 4, test A2]
2. **A cascade delete or a set-null of a parent row, and a raw SQL statement that clears or sets a file field.** The cascade and the clear free the file (its row goes, its hash is in the trash); the raw set fails the statement's commit. [Task 4, tests A4 and A5]
3. **An upload with no `Content-Length` that passes the limit, an upload that stops in the middle, and two uploads of one content while a sweep runs.** The first is 413 and leaves no temp file and no row; the second leaves no row; the third keeps one blob that both rows name. [Task 5, tests P3, P4 and P6; Task 8, tests U3 and U6]
4. **A blob path from a hash text with `../`, upper-case hex or 63 characters.** `path_of` gives `None` for each; no file outside `<data>/files/sha256/` is opened. [Task 5, test B1]
5. **A signed URL with a changed id, a changed end, a `sig` of the wrong length, an `exp` of `+1` or `01`, and a field whose `public` a migration turned off.** Each signed URL is refused before a read of the database; the file of the changed field is no longer public after the start sweep. [Task 6, test S2; Task 4, test A7]

## File Map

| Task | Creates | Modifies |
|---|---|---|
| 1 | `crates/ferrobase-data/tests/file_field.rs`, `crates/ferrobase-migrate/tests/file_column.rs`, `crates/ferrobase-data/tests/facts_1e2.rs` | `Cargo.toml` (`infer`, `percent-encoding`), `crates/ferrobase-data/src/{schema.rs,scalar.rs,database.rs,expr.rs,rule_sql.rs,rule.rs,order.rs,aggregate.rs,expand.rs,keys.rs,search.rs,lib.rs}`, `crates/ferrobase-data/tests/support/mod.rs` (the `column` arm), `crates/ferrobase-migrate/src/{ddl.rs,generate.rs}`, `crates/ferrobase/src/types_command.rs`, the facts file (part B) |
| 2 | | `client/src/{schema.ts,expand.ts,collection.ts}`, `client/tests/schema.test.ts`, `crates/ferrobase-data/src/schema.rs` (`FORMAT_VERSION` 6), each file of fact F11 |
| 3 | `crates/ferrobase-data/src/files/{mod.rs,rows.rs}`, `crates/ferrobase-data/tests/file_rows.rs` | `crates/ferrobase-data/src/{lib.rs,database.rs}` |
| 4 | `crates/ferrobase-data/src/files/refs.rs`, `crates/ferrobase-data/tests/file_refs.rs` | `crates/ferrobase-data/src/{database.rs,stamp.rs,files/mod.rs}` |
| 5 | `crates/ferrobase-data/src/files/{blobs.rs,service.rs,sniff.rs}`, `crates/ferrobase-data/tests/file_service.rs` | `crates/ferrobase-data/{Cargo.toml,src/files/mod.rs,src/lib.rs}` |
| 6 | `crates/ferrobase-data/src/files/urls.rs`, `crates/ferrobase/src/files_http.rs` (the key only), `crates/ferrobase/tests/file_keys.rs` | `crates/ferrobase-data/src/files/{mod.rs,service.rs}`, `crates/ferrobase/src/lib.rs` |
| 7 | `crates/ferrobase/src/file_settings.rs` | `crates/ferrobase/src/{serve_settings.rs,lib.rs,main.rs}`, `crates/ferrobase/tests/{serve_settings.rs,config_cli.rs}` |
| 8 | `crates/ferrobase/tests/common/files_scene.rs`, `crates/ferrobase/tests/files_upload.rs` | `crates/ferrobase/src/{files_http.rs,routes_http.rs}`, `crates/ferrobase/Cargo.toml` (`percent-encoding`) |
| 9 | `crates/ferrobase/tests/files_download.rs` | `crates/ferrobase/src/files_http.rs`, `crates/ferrobase/tests/common/files_scene.rs` |
| 10 | `crates/ferrobase/tests/files_sign.rs` | `crates/ferrobase/src/files_http.rs` |
| 11 | `crates/ferrobase/tests/files_serve.rs` | `crates/ferrobase/src/{backend.rs,lib.rs,dev/session.rs,files_http.rs}` |
| 12 | `crates/ferrobase-js/src/{files.rs,web/files.js}`, `crates/ferrobase-js/tests/files.rs` | `crates/ferrobase-js/src/{side.rs,shared.rs,pool.rs,web.rs,server_module.js,lib.rs}`, `client/src/server.d.ts`, `crates/ferrobase/src/backend.rs` (`attach_files`) |
| 13 | | `README.md`, `crates/ferrobase/tests/readme.rs`, `docs/specs/2026-12-12-services-1e-design.md`, `docs/specs/2026-11-30-ferrobase-design.md` |

## Names that the tasks share

| Name | Defined in | Used in |
|---|---|---|
| `FieldType::File(FileOptions)`, `FileOptions { public: bool, max_bytes: Option<u64>, types: Vec<String>, thumbs: Vec<String> }`, `FileOptions::allows_type(&self, file_type: &str) -> bool`, `FieldType::name()` gives `"file"` | Task 1 | 2, 4 |
| `FORMAT_VERSION = 6`; `file(options?)` of `@ferrobase/client/schema` | Task 2 | 3 to 13 |
| `ferrobase_data::files::{NewFile, FileRecord, FilePlace, FilesOp, FilesAnswer}`, `Database::files(&self, op: FilesOp) -> Result<FilesAnswer, DbError>` | Task 3 | 4, 5, 9 to 12 |
| `files::refs::{attach_new, settle, sweep_refs, file_fields}` (crate-private), `Feed::file_fields` | Task 4 | — |
| `ferrobase_data::files::{LocalBlobs, ByteRange, BlobStream, Files, FileLimits, PutFile, PutError, FilesTrim, sniff, check_name, inline_type}` | Task 5 | 6, 8 to 12 |
| `ferrobase_data::files::FileUrlKey` (`fn file_url_mac(&self, parts: &[&[u8]]) -> Result<[u8; 32], DbError>`) | Task 5 | 6, 12 |
| `ferrobase_data::files::UrlRefusal`, `Files::url(&self, id, expires_at: Option<i64>) -> Result<String, DbError>`, `Files::check_signature(&self, id, exp, sig) -> Result<i64, UrlRefusal>`; `ferrobase::files_http::MasterFileKey` | Task 6 | 8 to 12 |
| `ferrobase::file_settings::FileSettings { max_upload_mb, url_minutes, unattached_hours, uploads, uploads_per_user }`, `FileSettings::KEYS`, `FileSettings::resolve(&Layers, &Registry) -> anyhow::Result<FileSettings>`, `FileSettings::limits(&self) -> FileLimits`, `Settings::files` | Task 7 | 8, 11 |
| `ferrobase::files_http::{FileService, router}`, `FileService::new(files, caller, settings: &FileSettings, clock) -> FileService`, `FileService::with_plain_http`; `tests/common/files_scene.rs::Scene` | Task 8 | 9, 10, 11 |
| `files_http::{can_read, start_trim}`, `Backend::files` | Tasks 9, 11 | 10, 12 |
| `Pool::attach_files(&self, files: Arc<Files>)`, the side kinds `files.put`, `files.get`, `files.url`, `files.delete`, the export `files` of `ferrobase:server` | Task 12 | 13 |

---

## Stage A: the field type

### Task 1: The facts, and the field type `file` in the data core

**Files:**
- Create: `crates/ferrobase-data/tests/facts_1e2.rs`, `crates/ferrobase-data/tests/file_field.rs`, `crates/ferrobase-migrate/tests/file_column.rs`
- Modify: `Cargo.toml` (two lines of `[workspace.dependencies]`), `crates/ferrobase-data/Cargo.toml` (`infer`, and `percent-encoding` as a dev-dependency for the probe), each file of fact F7 in `crates/ferrobase-data/src`, `crates/ferrobase-migrate/src/{ddl.rs,generate.rs}`, `crates/ferrobase-migrate/tests/data_support_ddl.rs`, `crates/ferrobase/src/types_command.rs`, `crates/ferrobase-data/tests/support/mod.rs` (`column`), the facts file (part B answers)

**Interfaces:**
- Consumes: facts F6, F7, F9, F10.
- Produces:

```rust
// crates/ferrobase-data/src/schema.rs
/// The options of a `file` field (spec 6.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileOptions {
    /// A file of this field has a URL with no signature (spec 6.1).
    pub public: bool,
    /// The most bytes of a file that the field takes; `None`: the upload limit only.
    pub max_bytes: Option<u64>,
    /// The types that the field takes: `type/subtype` or `type/*`; empty: each type.
    pub types: Vec<String>,
    /// The thumbnail sizes `<w>x<h>` (part 1e-5 serves them).
    pub thumbs: Vec<String>,
}
impl FileOptions { pub fn allows_type(&self, file_type: &str) -> bool; }   // empty list, an equal entry, or `type/*` of its type
pub enum FieldType { /* … */ File(FileOptions) }                           // `name()` is "file"
```

**Rules (rulings 1 to 6):**
- `CompiledField` gets `public: Option<bool>`, `max_bytes: Option<serde_json::Value>` (with `present`, so that `null` is "present"), `types: Option<Vec<String>>`, `thumbs: Option<Vec<String>>`. For type `file`: each of the four must be present (`a field of type file needs "public"`, and so on); `maxBytes` is null or an integer from 1 to 2^53 − 1; a `default` is refused (`a file field cannot have a default`). For each other type: each of the four is refused with the existing message `the key "<key>" is only for a field of type file`.
- `field_problem` checks `types` (at most 32 entries, each `^[a-z0-9][a-z0-9!#$&^_.+-]*/([a-z0-9][a-z0-9!#$&^_.+-]*|\*)$` by a hand-written check of the characters, no duplicate) and `thumbs` (at most 4; each `<w>x<h>` of decimal integers 0 to 2048 with no sign and no leading zero, not `0x0`, no duplicate). The messages name the entry (`the type "image" is not type/subtype`, `the thumbnail size "0x0" …`, `a thumbnail side is at most 2048`, `at most 4 thumbnail sizes`, `the type "image/png" is given more than once`).
- `value_problem` (fact F7): a `file` value is null or a text with `is_ulid`; the message `a file id (a ULID of 26 characters)`. `normalize_value` and the read of a stored value treat it as text.
- Each other site of fact F7 treats `File` as `Relation` (ruling 5), except: `check_relations` and `check_link_field` skip it; `expand.rs` refuses it as "not a relation"; `keys.rs` refuses it as a key field; `search.rs` refuses it.
- `ferrobase-migrate`: `column_definition` gives `TEXT` with the check `length(<column>) = 26` and no `REFERENCES`; `Kind::of` gives `Kind::File` for a `TEXT` column with that check (fact B5); `Kind::name` gives `file`; `generate.rs:609` takes a text literal for `File`. The test support `column` (fact: `crates/ferrobase-data/tests/support/mod.rs:24`) gets the arm `"\"{name}\" TEXT CHECK (length(\"{name}\") = 26)"`.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; `HANG_GUARD` only on a failure path.

- [ ] **Step 1: Check the base.** Run `git -C /Users/nas/code/ferrobase-1e2 merge-base --is-ancestor 45bdf5e6 HEAD && echo ok` — Expected: `ok` (fact B1). Else STOP and report.

- [ ] **Step 2: Add the workspace lines.** In `Cargo.toml`, `[workspace.dependencies]`:

```toml
# The type of an uploaded file from its first bytes (part 1e-2, spec section 6.1). In Cargo.lock already.
infer = { version = "=0.22.0", default-features = false }
# The file name of an upload (`X-File-Name`, part 1e-2). In Cargo.lock already, through `url`.
percent-encoding = "=2.3.2"
```

In `crates/ferrobase-data/Cargo.toml`: `infer.workspace = true` in `[dependencies]` and `percent-encoding.workspace = true` in `[dev-dependencies]`.

- [ ] **Step 3: Write the probe test** `crates/ferrobase-data/tests/facts_1e2.rs` (facts B2, B3) and run it — `cargo test -p ferrobase-data --test facts_1e2 -- --nocapture`. It prints the answers; write them in the facts file under "Answers of Task 1". A changed answer of B2 changes Task 5's `sniff` tests: report it.

```rust
//! Facts B2 and B3 of docs/plans/2026-12-13-services-1e-files-facts.md.

#[test]
fn b2_what_infer_finds() {
    let cases: [(&str, &[u8]); 7] = [
        ("png", b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"),
        ("jpeg", b"\xff\xd8\xff\xe0\0\x10JFIF\0"),
        ("pdf", b"%PDF-1.7\n"),
        ("html", b"<!DOCTYPE html><html><body>x</body></html>"),
        ("svg", b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>"),
        ("xml svg", b"<?xml version=\"1.0\"?><svg xmlns=\"http://www.w3.org/2000/svg\"></svg>"),
        ("text", b"hello"),
    ];
    for (what, bytes) in cases {
        println!("B2 {what}: {:?}", infer::get(bytes).map(|kind| kind.mime_type()));
    }
    assert_eq!(infer::get(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR").map(|kind| kind.mime_type()), Some("image/png"));
}

#[test]
fn b3_percent_decoding() {
    let text = percent_encoding::percent_decode_str("a%20b%E2%82%AC").decode_utf8().unwrap();
    assert_eq!(text, "a b€");
    assert!(percent_encoding::percent_decode_str("%FF").decode_utf8().is_err());
}
```

- [ ] **Step 4: Answer B4, B5 and B6.** Add the variant `File(FileOptions)` with no arm and run `cargo build -p ferrobase-data -p ferrobase-migrate -p ferrobase`: write each error site under B4. Read `generate.rs:778` and `lex::normalize` for B5, and the code that a `Kind::same` of `false` reaches for B6.

- [ ] **Step 5: Write the failing tests** `crates/ferrobase-data/tests/file_field.rs`:

```rust
//! The field type `file` (part 1e-2, spec 6.1; plan rulings 1 to 6).
use ferrobase_data::{FieldType, PackageName, Schema};

/// A compiled schema (format 5 until Task 2) with one collection `notes` and the field `f`.
fn compiled(field: &str) -> String {
    format!(
        r#"{{"formatVersion": 5, "collections": {{"notes": {{"fields": {{"f": {field}}}, "indexes": [],
        "rules": {{"read": {{}}, "create": null, "update": null, "delete": null}}}}}}}}"#
    )
}

fn parse(field: &str) -> Result<Schema, String> {
    Schema::from_compiled(&PackageName::parse("app").unwrap(), &compiled(field)).map_err(|error| error.to_string())
}

const NONE: &str = r#""public": false, "maxBytes": null, "types": [], "thumbs": []"#;

#[test]
fn f1_a_file_field_compiles_with_its_options() {
    let schema = parse(r#"{"type": "file", "required": false, "public": true, "maxBytes": 1000, "types": ["image/png", "image/*"], "thumbs": ["200x200", "800x0"]}"#).unwrap();
    let field = &schema.collections.values().next().unwrap().fields["f"];
    let FieldType::File(options) = &field.field_type else { panic!("not a file field: {:?}", field.field_type) };
    assert!(options.public);
    assert_eq!(options.max_bytes, Some(1000));
    assert_eq!(options.types, vec!["image/png".to_string(), "image/*".to_string()]);
    assert_eq!(options.thumbs, vec!["200x200".to_string(), "800x0".to_string()]);
    assert_eq!(field.field_type.name(), "file");
    assert!(options.allows_type("image/png") && options.allows_type("image/webp") && !options.allows_type("application/pdf"));
}

#[test]
fn f2_each_option_is_checked() {
    let file = |rest: &str| format!(r#"{{"type": "file", "required": false, {rest}}}"#);
    let refused = [
        (file(r#""maxBytes": null, "types": [], "thumbs": []"#), "needs \"public\""),
        (file(r#""public": false, "types": [], "thumbs": []"#), "needs \"maxBytes\""),
        (file(r#""public": false, "maxBytes": 0, "types": [], "thumbs": []"#), "maxBytes"),
        (file(r#""public": false, "maxBytes": null, "types": ["image"], "thumbs": []"#), "\"image\""),
        (file(r#""public": false, "maxBytes": null, "types": ["Image/PNG"], "thumbs": []"#), "\"Image/PNG\""),
        (file(r#""public": false, "maxBytes": null, "types": ["image/png", "image/png"], "thumbs": []"#), "more than once"),
        (file(r#""public": false, "maxBytes": null, "types": [], "thumbs": ["0x0"]"#), "\"0x0\""),
        (file(r#""public": false, "maxBytes": null, "types": [], "thumbs": ["4096x10"]"#), "2048"),
        (file(r#""public": false, "maxBytes": null, "types": [], "thumbs": ["1x1", "2x2", "3x3", "4x4", "5x5"]"#), "at most 4"),
        (file(&format!(r#"{NONE}, "default": "01J00000000000000000000000""#)), "cannot have a default"),
        (r#"{"type": "text", "required": false, "public": true}"#.to_string(), "only for a field of type file"),
    ];
    for (field, wanted) in &refused {
        let error = parse(field).err().unwrap_or_else(|| panic!("accepted: {field}"));
        assert!(error.contains(wanted), "{field}: {error}");
    }
    parse(&file(NONE)).unwrap();
}

#[test]
fn f3_a_file_field_is_compared_as_a_relation_and_never_expanded() {
    let schema = parse(&format!(r#"{{"type": "file", "required": false, {NONE}}}"#)).unwrap();
    let collection = schema.collections.values().next().unwrap();
    let user = ferrobase_data::test_user("u1", "member");
    let equal: ferrobase_data::Expr = serde_json::from_str(r#"{"f": {"_eq": "01J00000000000000000000000"}}"#).unwrap();
    collection.check_filter(&equal, &user).unwrap();
    let ordered: ferrobase_data::Expr = serde_json::from_str(r#"{"f": {"_gt": "01J00000000000000000000000"}}"#).unwrap();
    assert!(collection.check_filter(&ordered, &user).is_err(), "an ordering of a file field is refused as for a relation");
    let name = schema.collections.keys().next().unwrap().clone();
    assert!(schema.expand_plan(&name, &["f".to_string()]).is_err(), "a file field cannot be expanded");
}
```

`crates/ferrobase-migrate/tests/file_column.rs`: the column definition of a `file` field is `"f" TEXT CONSTRAINT "<check name>" CHECK (length("f") = 26)` (the name from `check_name`), and a database made with it reads back as kind `file`: a schema change of `f` from `file` to `text` is the change of kind of fact B6, and from `file` to `file` with other options is no change. Write the test with the helpers of `crates/ferrobase-migrate/tests/compare.rs` and `generate.rs` (read them first). In `crates/ferrobase-migrate/tests/data_support_ddl.rs`, add the field `"attachment": { "type": "file", "required": false, "public": false, "maxBytes": null, "types": [], "thumbs": [] }` to `items` of `TYPES`: the test then holds the arm of the data test helper `column` equal to the canonical DDL.

If `Expr` does not parse from `serde_json` as written, use the parse function that the tests of `expr.rs` use; the assertions stay.

- [ ] **Step 6: Add the variant with wrong bodies** (`compile_field` maps `"file"` to `FileOptions { public: false, max_bytes: None, types: vec![], thumbs: vec![] }` and checks nothing; `allows_type` gives `false`; each other site gets the arm of `Relation`), run `cargo test -p ferrobase-data --test file_field` and `cargo test -p ferrobase-migrate --test file_column` — Expected: FAIL on the assertions.

- [ ] **Step 7: Implement** the rules above.

- [ ] **Step 8: Run** `cargo test -p ferrobase-data --test file_field --test facts_1e2`, `cargo test -p ferrobase-data --lib`, `cargo test -p ferrobase-migrate`, `cargo test -p ferrobase --test types_command` — Expected: PASS.

- [ ] **Step 9: The last commands** (Global Constraints). Commit:

```bash
git add Cargo.toml Cargo.lock crates/ferrobase-data crates/ferrobase-migrate crates/ferrobase/src/types_command.rs docs/plans/2026-12-13-services-1e-files-facts.md
git commit -m "data: the field type file, its options and its column"
```

### Task 2: `file()` of the client, and format 6

**Files:**
- Modify: `client/src/schema.ts`, `client/src/expand.ts`, `client/src/collection.ts`, `client/tests/schema.test.ts`, `crates/ferrobase-data/src/schema.rs` (`FORMAT_VERSION` and its doc comment), each file of fact F11, `crates/ferrobase-data/tests/file_field.rs` (format 6)

**Interfaces:**
- Consumes: Task 1; facts F10, F11.
- Produces: `FORMAT_VERSION = 6`; in `@ferrobase/client/schema`:

```ts
export interface FileOptions {
    required?: boolean
    unique?: boolean
    /** A file of this field has a URL with no signature. */
    public?: boolean
    /** The most bytes of a file; with no value, the upload limit of the server. */
    maxBytes?: number
    /** `type/subtype` or `type/*`; with no value, each type. */
    types?: readonly string[]
    /** Thumbnail sizes `<w>x<h>` (part 1e-5). */
    thumbs?: readonly string[]
}
export function file<O extends FileOptions = {}>(options?: O): FieldSpec<string, IsRequired<O>, false, 'equality'>
```

**Rules:**
- `CompiledField` gets the shape `{ type: 'file'; required: boolean; public: boolean; maxBytes: number | null; types: string[]; thumbs: string[]; read?: Condition; write?: Condition }`, with the keys in this order. `file()` writes all four option keys (ruling 1); it has no `default` (the type of `O` has no `default`).
- The rule builders refuse an ordering of a `file` field as of a `relation` field (lines 502 and 980 of fact F10).
- `expand.ts` and `collection.ts` (fact F10) do not take a `file` field as a relation: no change of their test, read them and confirm.
- `formatVersion` is 6 in `CompiledSchema`, in the compiled object, and in each file of fact F11. Change each file with the Edit tool (`replace_all` of the literal of that file); run the `rg` of fact F11 at the end: it must find no file.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input.

- [ ] **Step 1: Write the failing tests.** In `client/tests/schema.test.ts`, in `describe('compiled schema')`:

```ts
    it('compiles a file field with each option, and with none', () => {
        const schema = defineSchema({
            notes: collection({
                fields: {
                    photo: file({ required: true, public: true, maxBytes: 1000, types: ['image/*'], thumbs: ['200x200'] }),
                    doc: file(),
                },
            }),
        })
        const compiled = compileSchema(schema)
        expect(compiled.formatVersion).toBe(6)
        expect(compiled.collections.notes.fields.photo).toEqual({
            type: 'file', required: true, public: true, maxBytes: 1000, types: ['image/*'], thumbs: ['200x200'],
        })
        expect(Object.keys(compiled.collections.notes.fields.doc)).toEqual(['type', 'required', 'public', 'maxBytes', 'types', 'thumbs'])
        expect(compiled.collections.notes.fields.doc).toEqual({ type: 'file', required: false, public: false, maxBytes: null, types: [], thumbs: [] })
    })
```

Use the names that the file's other tests use for the schema and the compile (read the top of the file; `defineSchema` and `compileSchema` stand for them). Add a test in the `rules` block: an ordering rule on a `file` field throws with the message of a relation field. In `crates/ferrobase-data/tests/file_field.rs` add:

```rust
#[test]
fn f4_the_format_is_6() {
    assert_eq!(ferrobase_data::schema::FORMAT_VERSION, 6);
    let old = compiled(&format!(r#"{{"type": "file", "required": false, {NONE}}}"#));
    let error = Schema::from_compiled(&PackageName::parse("app").unwrap(), &old).err().unwrap().to_string();
    assert!(error.contains("formatVersion 5") && error.contains("reads formatVersion 6"), "{error}");
}
```

(`compiled` still writes 5 here; after Step 3 the other tests of the file use a `compiled6` helper with 6.)

- [ ] **Step 2: Add `file()` that compiles to `{ type: 'file', required }` only, and run** `pnpm --dir client exec vitest run tests/schema.test.ts` and `cargo test -p ferrobase-data --test file_field` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** `file()`, the type, the rule refusal and the format 6 (each file of F11).

- [ ] **Step 4: Run** `pnpm --dir client exec vitest run tests/schema.test.ts`, `pnpm --dir client typecheck`, `cargo test -p ferrobase-data --test file_field`, `cargo test -p ferrobase-data`, `cargo test -p ferrobase-migrate`, `cargo test -p ferrobase-sync --lib`, `cargo test -p ferrobase-js --test kv` — Expected: PASS. The `rg` of fact F11 finds no file.

- [ ] **Step 5: The last commands**, then commit:

```bash
git add client crates
git commit -m "schema: file() in the client builder, and format 6"
```

## Stage B: the tables and the references

### Task 3: The tables `_files`, `_file_refs`, `_file_trash` and their writer ops

**Files:**
- Create: `crates/ferrobase-data/src/files/mod.rs`, `crates/ferrobase-data/src/files/rows.rs`, `crates/ferrobase-data/tests/file_rows.rs`
- Modify: `crates/ferrobase-data/src/lib.rs` (`pub mod files`), `crates/ferrobase-data/src/database.rs` (the DDL at open, `WriterCommand::Files`, `Database::files`)

**Interfaces:**
- Consumes: fact F19 (the form of `kv`), fact F9.
- Produces:

```rust
// crates/ferrobase-data/src/files/rows.rs (re-exported by files/mod.rs)
pub(crate) const FILES_DDL: &str;
/// A new row of `_files`: what an upload made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewFile { pub id: String, pub hash: String, pub size: u64, pub file_type: String, pub name: String, pub owner: Option<UserId> }
/// The place of an attached file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilePlace { pub collection: CollectionName, pub record: RowId, pub field: String }
/// One row of `_files`, with its place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRecord {
    pub id: String, pub hash: String, pub size: u64, pub file_type: String, pub name: String, pub owner: Option<UserId>,
    pub public: bool, pub created_at: i64, pub attached_at: Option<i64>, pub place: Option<FilePlace>,
}
pub enum FilesOp {
    Create(NewFile),                 // writer; created_at = the clock of the writer
    Get { id: String },              // reader
    DeleteUnattached { id: String }, // writer; `not_found` with no row, `conflict` when attached
    Intent { hash: String },         // writer; INSERT OR IGNORE into _file_trash
    TrashPage { limit: usize },      // reader; the oldest hashes of the trash
    HashInUse { hash: String },      // reader; a row of `_files` names the hash
    TrashDone { hash: String },      // writer; deletes the trash row
    Trim { before: i64 },            // writer; deletes each unattached row with created_at < before, hashes to the trash
    SweepRefs,                       // writer; Task 4 fills it, Task 3 answers Swept(0)
}
pub enum FilesAnswer { Created(FileRecord), Found(Option<FileRecord>), Deleted, Done, Hashes(Vec<String>), InUse(bool), Trimmed(usize), Swept(usize) }
impl Database { pub fn files(&self, op: FilesOp) -> Result<FilesAnswer, DbError>; }
```

**Rules:**
- The DDL (constant text, run at open after `CRON_DDL`, fact F19):

```sql
CREATE TABLE IF NOT EXISTS _files (
    id TEXT PRIMARY KEY,
    hash TEXT NOT NULL CHECK (length(hash) = 64),
    size INTEGER NOT NULL CHECK (size >= 0),
    type TEXT NOT NULL,
    name TEXT NOT NULL,
    owner TEXT,
    public INTEGER NOT NULL DEFAULT 0 CHECK (public IN (0, 1)),
    created_at INTEGER NOT NULL,
    attached_at INTEGER
) STRICT, WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS _files_hash ON _files (hash);
CREATE INDEX IF NOT EXISTS _files_unattached ON _files (attached_at, created_at);
CREATE TABLE IF NOT EXISTS _file_refs (
    file TEXT PRIMARY KEY,
    collection TEXT NOT NULL,
    record TEXT NOT NULL,
    field TEXT NOT NULL,
    UNIQUE (collection, record, field)
) STRICT, WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS _file_trash (
    hash TEXT PRIMARY KEY,
    at INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS _file_trash_at ON _file_trash (at);
```

- Each delete of a `_files` row goes through one private function `forget(conn, id, now) -> rusqlite::Result<bool>`: it deletes the `_file_refs` row of the file, deletes the `_files` row with `RETURNING hash`, and puts the hash in `_file_trash` (`INSERT OR IGNORE`). `DeleteUnattached`, `Trim` and Task 4 use it.
- A write op is its own small transaction on the writer (`files_alone`, as `kv_alone`), with no sequence number and no `Commit`. A read op runs on a reader (`with_reader`). The op's errors are `DbError` with the codes `not_found`, `conflict`, `invalid_row` (a hash that is not 64 lower hex, a size above `i64::MAX`) and `storage`.
- `Get` reads `_files` left-joined with `_file_refs`; a `collection` text that does not parse (`CollectionName::parse`) is `storage` with the id, never a panic.
- The tables start with `_`: the capture ignores them and raw SQL cannot use them (facts F16, F17).

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; the clock is a `TestClock`.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase-data/tests/file_rows.rs` (open a `Database` on a `TestClock` as `crates/ferrobase-js/tests/kv.rs` does with `Options`, fact F33, with the schema `{"formatVersion": 6, "collections": {}}`):
  - **R1 `create_and_get`:** `Create(NewFile { id: test_id("f1"), hash: "a".repeat(64), size: 3, file_type: "text/plain", name: "a.txt", owner: Some("u1".into()) })` gives `Created(record)` with `created_at` the clock, `attached_at: None`, `public: false`, `place: None`; `Get` gives `Found(Some(record))` equal to it; `Get` of `test_id("nope")` gives `Found(None)`.
  - **R2 `a_bad_hash_is_refused`:** a hash of 63 characters, of upper-case hex, and with `/` each gives `invalid_row`; no row exists after.
  - **R3 `delete_unattached`:** `DeleteUnattached` of R1's row gives `Deleted`; `Get` gives `Found(None)`; `TrashPage { limit: 10 }` gives `Hashes(vec!["a".repeat(64)])`; a second `DeleteUnattached` is `not_found`. A row with a `_file_refs` row (written with `db.with_writer`, the one place a test writes the table) is `conflict`, and stays.
  - **R4 `trim_deletes_old_unattached_rows`:** three rows at clock 1 000, 2 000 and 3 000 (move the clock between); one of them attached (as in R3); `Trim { before: 2 500 }` gives `Trimmed(1)`: the unattached row of 1 000 goes, the attached one of 2 000 and the row of 3 000 stay; its hash is in the trash.
  - **R5 `intent_trash_and_use`:** `Intent { hash: h }` two times gives `Done` and one trash row; `HashInUse { hash: h }` is `InUse(false)`, and `InUse(true)` after a `Create` with `h`; `TrashDone { hash: h }` removes the trash row; `TrashPage` is then empty (the twin: it was not empty before).
  - **R6 `raw_sql_cannot_reach_the_tables`:** `db.sql(origin, "SELECT count(*) FROM _files", &[])`, `… FROM _file_refs`, `… FROM _file_trash` and `DELETE FROM _files` each give `forbidden_sql` (fact F17; the origin as in fact B7 of 1e-1: `Origin { request_id: "t".into(), caller: None, depth: 0, chain: Vec::new(), mark: None }`).

- [ ] **Step 2: Add the module, the DDL and `Database::files` with a body that answers `Done` for each op**, run `cargo test -p ferrobase-data --test file_rows` — Expected: FAIL on the assertions (R6 passes already; it holds the rule).

- [ ] **Step 3: Implement** the ops by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase-data --test file_rows --test kv` — Expected: PASS.

- [ ] **Step 5: The last commands**, then commit:

```bash
git add crates/ferrobase-data
git commit -m "data: the tables of files and their writer ops"
```

### Task 4: Attach, settle and the sweep of references **[Security]**

**Files:**
- Create: `crates/ferrobase-data/src/files/refs.rs`, `crates/ferrobase-data/tests/file_refs.rs`
- Modify: `crates/ferrobase-data/src/database.rs` (`apply`, `finish_batch`, `Feed`, the four `Feed` literals, `FilesOp::SweepRefs`), `crates/ferrobase-data/src/stamp.rs` (the `Feed` of its unit test), `crates/ferrobase-data/src/files/mod.rs`

**Interfaces:**
- Consumes: Tasks 1 and 3; facts F12 to F18.
- Produces (crate-private):

```rust
// crates/ferrobase-data/src/files/refs.rs
/// The `file` fields of each collection, by name order: `Feed::file_fields`.
pub(crate) fn file_fields(schema: &Schema) -> BTreeMap<CollectionName, Vec<String>>;
/// The attach check of a record write (ruling 7): for each `file` field of `row` whose value is a file id that differs
/// from `old`, the checks of ruling 11 and 12, then the `_file_refs` row.
pub(crate) fn attach_new(conn: &Connection, authority: &Authority, collection: &CollectionName, spec: &Collection, row: &Row, old: Option<&Row>) -> Result<(), WriteError>;
/// The settle of a commit (ruling 8), from the capture of the batch.
pub(crate) fn settle(conn: &Connection, feed: &Feed<'_>, at: i64) -> Result<(), WriteError>;
/// The sweep of references at a start (ruling 26): the count of files that it freed.
pub(crate) fn sweep_refs(conn: &Connection, schema: &Schema, now: i64) -> Result<usize, WriteError>;
```

`Feed` gets `pub(crate) file_fields: &'a BTreeMap<CollectionName, Vec<String>>`, made with `file_fields(&schema)` where `tables` and `columns` are made.

**Rules:**
- `attach_new` runs in `apply` right after each `check_relations` (insert and update, fact F12). For a file id `x` in field `f`: read `_files` and `_file_refs` of `x`. Refuse with the one message of ruling 11 when there is no row, when a `_file_refs` row exists, or when the authority is a user whose id is not the `owner` (a row with `owner` null is the server's: only `Authority::Full` attaches it). Then, for the owner only: `size > max_bytes` gives `invalid_row` `field "<f>": the file has <size> bytes; the field takes at most <max> bytes`; a type that `allows_type` refuses gives `field "<f>": the type <type> is not one of <types>`. Then `INSERT INTO _file_refs (file, collection, record, field) VALUES (?1, ?2, ?3, ?4)`; a primary key failure (the same file two times in one batch) is the message of ruling 11.
- `settle` runs first in `finish_batch` (before `stamp`). It reads `feed.capture.all()` in order. For each change of a table of `feed.tables` whose collection has `file` fields, for each such field at its column index (`feed.columns`): an old file id that the new values do not hold leaves its place; a new file id that the old values did not hold comes to the place `(collection, id, field)` (`id_in`, fact F16). The last event of each file id decides: "left" → `forget` (Task 3); "came to P" → the `_file_refs` row of the id must be P (else `invalid_row`, field `<f>`, `field "<f>": a file field is set only by a record write`), and then `UPDATE _files SET attached_at = ?1, public = ?2 WHERE id = ?3` with the batch's `at` and the field's `public`. A stored value that is not UTF-8 is a file id that has no `_file_refs` row (refused).
- `sweep_refs` reads `SELECT DISTINCT collection, field FROM _file_refs`; for each pair that is not a `file` field of the schema, it frees each file of the pair (`forget`); for each pair that is, it reads the refs of the pair with bound values and the record with `read_row` (fact F13), frees each file whose record is gone or whose field holds another value, and sets `public` of the files of the pair to the field's `public` (`UPDATE _files SET public = ?1 WHERE id IN (SELECT file FROM _file_refs WHERE collection = ?2 AND field = ?3)`). `FilesOp::SweepRefs` runs it in its own transaction and answers `Swept(n)`.
- No new SQL text is built from a value (Global Constraints): the statements above are constants; the record read is `read_row`.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; the clock is a `TestClock`; ids are `test_id`.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase-data/tests/file_refs.rs`. The schema (format 6): collection `parents` (`title` text), collection `notes` with `owner` (text), `parent` (relation to `parents`, `onDelete: cascade`), `other_parent` (relation to `parents`, `setNull`, not required), `doc` (file, `public: false`, `maxBytes: 10`, `types: ["text/plain"]`), `photo` (file, `public: true`, no limits); each rule `{}`. The DDL with `data_support::ddl` (fact F33's model). A helper `upload(db, name, owner: Option<&str>, size, file_type) -> String` makes a row with `FilesOp::Create` (hash = the name's bytes in hex, padded with `0` to 64). Users `u1` and `u2` (`test_user`). Each test asserts with `FilesOp::Get`:
  - **A1 `attach_by_insert_and_update`:** `u1` inserts a note with `doc` = its own file: the write commits; `Get` gives `attached_at: Some(clock)`, `public: false`, `place: Some(FilePlace { collection: notes, record: <id>, field: "doc" })`. An update that sets `photo` to another file of `u1` attaches it with `public: true`.
  - **A2 `one_answer_for_no_file_another_users_file_and_an_attached_file`:** `u1` sets `doc` to (a) `test_id("none")`, (b) a file of `u2`, (c) a file of `u1` that is attached to another note. Each gives `WriteError::InvalidRow` with `field == Some("doc")` and the same message text; the three messages are equal; no new `_file_refs` row exists (count with `db.read_for_tests`). The twin: the same write with a fresh file of `u1` commits.
  - **A3 `limits_of_the_field`:** `u1` sets `doc` to its file of 11 bytes: `invalid_row` with `10 bytes`; to its file of type `image/png`: `invalid_row` with `text/plain`. `Authority::Full` (`db.write_as`) attaches a file of `u2` and a file with owner null.
  - **A4 `a_delete_a_cascade_and_a_set_null_free_the_files`:** a note with `doc` and `parent`; a delete of the parent (cascade) frees `doc`: `Get` gives `Found(None)` and the trash holds its hash. A note with `photo` and `other_parent`: the delete of that parent (set null) leaves the note and its `photo` (the file is not in a relation field: `photo` stays attached). A delete of a note frees its `photo`. An update that sets `doc` to null frees the old file; an update from file A to file B frees A and attaches B.
  - **A5 `raw_sql_clears_and_cannot_set`:** `db.sql(origin, "UPDATE app_notes SET doc = NULL WHERE id = ?", [id])` (the table name of the schema, fact F7 `name.table()`) frees the file; `UPDATE … SET doc = ?` with a fresh file id of nobody is refused with `invalid_row` and the text `set only by a record write`, and the note keeps its value (read it back).
  - **A6 `two_places_in_one_batch`:** one batch of two inserts that set `doc` of both notes to one file: `invalid_row`, the message of ruling 11, nothing commits. One batch that sets `doc` to A and then (a second op) to B frees A and keeps B; one batch that inserts a note with A and deletes it frees A.
  - **A7 `the_sweep_of_references`:** a file attached to `photo` (public), then a second database open with a schema where `photo` has `public: false`: `SweepRefs` sets `public: false`. A schema with no field `doc` (a migration dropped it): `SweepRefs` frees the file of `doc` (`Swept(1)`). A `_file_refs` row whose record was deleted by `db.with_writer` raw SQL (a path that the settle does not see): `SweepRefs` frees it.

- [ ] **Step 2: Add `attach_new`, `settle` and `sweep_refs` that do nothing (`Ok`, `Ok(0)`) and wire them**, run `cargo test -p ferrobase-data --test file_refs` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase-data --test file_refs --test file_rows`, `cargo test -p ferrobase-data --lib`, and the tests of the write paths that this task touched: `cargo test -p ferrobase-data --test database --test raw_sql --test transaction --test system_write --test before_commit --test seq --test hook_session` — Expected: PASS.

- [ ] **Step 5: The last commands**, then commit with the security checks in the body (A2: one answer for three refusals, no ref written; A3: the owner check before the limits; A5: raw SQL cannot attach; A6: one file in one place; A7: the public flag follows the schema):

```bash
git add crates/ferrobase-data
git commit -m "data: attach and settle the references of files in each write path"
```

## Stage C: the blob store and the service

### Task 5: The local blob store and the `Files` service **[Security]**

**Files:**
- Create: `crates/ferrobase-data/src/files/blobs.rs`, `crates/ferrobase-data/src/files/service.rs`, `crates/ferrobase-data/src/files/sniff.rs`, `crates/ferrobase-data/tests/file_service.rs`
- Modify: `crates/ferrobase-data/Cargo.toml` (`bytes.workspace = true`; `data-encoding.workspace = true`), `crates/ferrobase-data/src/files/mod.rs`, `crates/ferrobase-data/src/lib.rs`

**Interfaces:**
- Consumes: Task 3; facts B2, F9.
- Produces:

```rust
// blobs.rs
pub struct LocalBlobs { /* root */ }
/// A byte range of a blob: `start` and the count of bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteRange { pub start: u64, pub len: u64 }
/// The bytes of one blob, read in chunks of at most 64 KiB.
pub struct BlobStream { /* tokio::fs::File, the bytes left */ }
impl BlobStream { pub async fn next_chunk(&mut self) -> std::io::Result<Option<bytes::Bytes>>; }
impl LocalBlobs {
    pub fn open(root: &Path) -> std::io::Result<LocalBlobs>;          // makes root, root/sha256, root/tmp (0700); empties root/tmp
    pub fn path_of(&self, hash: &str) -> Option<PathBuf>;              // Some only for 64 lower-case hex: root/sha256/aa/bb/<hash>
    pub async fn put(&self, hash: &str, temp: TempBlob) -> std::io::Result<()>; // rename, or drop the temp when the blob exists
    pub async fn exists(&self, hash: &str) -> std::io::Result<bool>;
    pub async fn open(&self, hash: &str, range: Option<ByteRange>) -> std::io::Result<BlobStream>;
    pub async fn delete(&self, hash: &str) -> std::io::Result<bool>;
}
// sniff.rs
pub fn sniff(first: &[u8], claimed: Option<&str>) -> String;          // ruling 15
pub fn inline_type(file_type: &str) -> bool;                           // ruling 15, the inline list
pub fn check_name(name: &str) -> Result<(), String>;                   // ruling 16
// service.rs
#[derive(Debug, Clone)]
pub struct FileLimits { pub max_upload_bytes: u64, pub url_life: Duration, pub unattached: Duration }
pub struct PutFile<'a> { pub owner: Option<&'a UserId>, pub name: &'a str, pub claimed_type: Option<&'a str> }
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PutError { TooLarge { limit: u64 }, Cut, Invalid(String), Storage(String) }
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FilesTrim { pub rows: usize, pub blobs: usize }
pub struct Files { /* database, blobs, pending hashes, key, limits, origin */ }
impl Files {
    pub fn open(root: &Path, database: Arc<Database>, key: Arc<dyn FileUrlKey>, limits: FileLimits, origin: String) -> std::io::Result<Files>;
    pub async fn put(&self, put: PutFile<'_>, body: tokio::sync::mpsc::Receiver<Result<bytes::Bytes, std::io::Error>>) -> Result<FileRecord, PutError>;
    pub fn get(&self, id: &str) -> Result<Option<FileRecord>, DbError>;
    pub async fn open_blob(&self, record: &FileRecord, range: Option<ByteRange>) -> std::io::Result<BlobStream>;
    pub fn delete_unattached(&self, id: &str) -> Result<(), DbError>;
    pub async fn sweep(&self) -> Result<usize, DbError>;               // the trash, page by page (100)
    pub async fn trim(&self) -> Result<FilesTrim, DbError>;            // Trim { before: now - unattached }, then sweep
    pub fn limits(&self) -> &FileLimits;
    pub fn now_ms(&self) -> i64;                                       // the clock of the database
}
```

`FileUrlKey` comes in Task 6; this task declares it in `files/mod.rs` with its one method (`fn file_url_mac(&self, parts: &[&[u8]]) -> Result<[u8; 32], DbError>`), so that `Files::open` has its final signature.

**Rules:**
- `put`: check the name (`check_name`, else `Invalid`); make a temp file in `root/tmp` with a random name (16 random bytes as hex, `create_new`, mode 0600); read the receiver; for each chunk add the size (a sum above `max_upload_bytes` stops at once: the temp file is deleted, `TooLarge`), hash it (SHA-256), keep the first 8 KiB for the sniff, write it; an `Err` chunk is `Cut` (temp deleted). At the end: `sync_all`; the hash as 64 lower-case hex; add the hash to the pending set; `FilesOp::Intent`; `LocalBlobs::put`; `FilesOp::Create` with a new ULID (`new_ulid` with 10 random bytes) and the sniffed type; remove the hash from the pending set (also on each error path, with a guard value whose drop removes it). The blocking database calls run on `spawn_blocking`.
- `LocalBlobs::put`: when the blob exists, delete the temp file; else rename the temp to the blob path (make its two parent directories, 0700), set mode 0600, and `sync_all` the parent directory.
- `sweep`: for each page of `TrashPage { limit: 100 }`, for each hash, under the lock of the pending set: skip a pending hash; when `HashInUse` is true, `TrashDone`; else delete the blob, then `TrashDone`. The sum of deleted blobs is the answer. A blob that is already gone counts 0.
- `sniff` (fact B2): the `mime_type()` of `infer::get(first)` when it is `Some`; else the claim lower-cased, cut at `;`, trimmed, when it is `type/subtype` of token characters; else `application/octet-stream`.
- `check_name`: 1 to 255 bytes; no character below U+0020 and no U+007F; else the message `the file name is 1 to 255 bytes of text with no control character`.
- No log line holds a name or bytes.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input (the random names of temp files are never asserted); the clock is a `TestClock`; a body is a channel that the test fills.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase-data/tests/file_service.rs` (a `Database` as in Task 3; a test key `struct Key; impl FileUrlKey for Key` that gives `[7; 32]`; `Files::open(dir.join("files"), db, Arc::new(Key), FileLimits { max_upload_bytes: 1024, url_life: Duration::from_secs(3600), unattached: Duration::from_secs(86_400) }, "https://a.example".into())`; a helper `body(chunks: &[&[u8]]) -> Receiver` that sends each chunk and drops the sender; a helper `blob_files(root) -> Vec<PathBuf>` that lists `sha256/` recursively):
  - **B1 `a_path_is_only_from_a_hash`:** `path_of` of `"a".repeat(64)` ends with `sha256/aa/aa/<hash>`; of `"A".repeat(64)`, of `"a".repeat(63)`, of `format!("../{}", "a".repeat(61))` and of `"g".repeat(64)` is `None`.
  - **P1 `put_stores_one_blob_and_one_row`:** `put` of `["hello ", "world"]` with name `a.txt`, claim `text/plain`, owner `u1`: the record has `size: 11`, `hash` = SHA-256 of `hello world` in hex (a constant in the test), `file_type: "text/plain"`, `owner: Some("u1")`; the blob file holds `hello world`; `root/tmp` is empty.
  - **P2 `two_uploads_of_one_content_keep_one_blob`:** two `put`s of the same bytes give two rows with one hash; `blob_files` has one entry.
  - **P3 `an_upload_over_the_limit`:** `put` of chunks of 600 and 600 bytes gives `TooLarge { limit: 1024 }`; no row (`TrashPage` holds no intent either: the stop is before the intent), no blob, `root/tmp` is empty.
  - **P4 `a_cut_upload_leaves_nothing`:** a body that sends `Ok("abc")` and then `Err(io::Error::other("gone"))` gives `Cut`; no row, `root/tmp` is empty.
  - **P5 `a_crash_between_the_write_and_the_rename`:** write a file into `root/tmp/` by hand (the state that a crash leaves), drop the service, open it again: `root/tmp` is empty, and no `_files` row exists.
  - **P6 `the_sweep_keeps_a_blob_that_a_row_names`:** two rows of one hash; `delete_unattached` of the first; `sweep` gives 0 and the blob stays; `delete_unattached` of the second; `sweep` gives 1 and `blob_files` is empty; the trash is empty. An `Intent` with no row (the crash of ruling 13: write the blob with `LocalBlobs::put` and send `FilesOp::Intent`): `sweep` deletes it.
  - **P7 `trim_by_the_clock`:** a `put`, the clock moved by 23 hours: `trim` gives `FilesTrim { rows: 0, blobs: 0 }`; moved 2 more hours: `FilesTrim { rows: 1, blobs: 1 }`.
  - **P8 `open_blob_and_ranges`:** after P1's `put`, `open_blob(&record, None)` reads `hello world`; with `ByteRange { start: 6, len: 5 }` reads `world`.
  - **N1 `sniff_and_names`:** `sniff(PNG bytes, Some("text/html"))` is `image/png`; `sniff(b"hello", Some("Text/Plain; charset=utf-8"))` is `text/plain`; `sniff(b"hello", Some("not a type"))` and `sniff(b"hello", None)` are `application/octet-stream`; the HTML and SVG bytes of fact B2 with the claim `image/png` give a type for which `inline_type` is true only when fact B2 says that `infer` finds an image (write the expected values from the answers of B2). `inline_type`: true for `image/png`, `application/pdf`, `audio/mpeg`, `video/mp4`, `text/plain`; false for `image/svg+xml`, `text/html`, `application/xml`, `application/octet-stream`. `check_name`: `a.txt` and 255 bytes of `é` cut to 254 bytes are accepted; an empty text, 256 bytes, `a\nb` and `a\u{7f}` are refused.

- [ ] **Step 2: Add the names with wrong bodies** (`path_of` gives `None`; `put` gives `Storage("todo")`; `sweep` and `trim` give 0; `sniff` gives the claim; `inline_type` gives `false`; `check_name` gives `Ok`), run `cargo test -p ferrobase-data --test file_service` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase-data --test file_service --test file_rows` — Expected: PASS.

- [ ] **Step 5: The last commands**, then commit with the security checks in the body (B1: a path from 64 lower hex only; P3: the limit cuts the stream, no temp file; P4 and P5: no row and no temp file after a cut or a crash; P6: a blob goes only when no row names it; N1: the inline list):

```bash
git add crates/ferrobase-data
git commit -m "data: the local blob store and the Files service"
```

### Task 6: Signed URLs and the key of file URLs **[Security]**

**Files:**
- Create: `crates/ferrobase-data/src/files/urls.rs`, `crates/ferrobase/src/files_http.rs` (`MasterFileKey` only), `crates/ferrobase/tests/file_keys.rs`
- Modify: `crates/ferrobase-data/src/files/{mod.rs,service.rs}`, `crates/ferrobase-data/tests/file_service.rs`, `crates/ferrobase/src/lib.rs` (`pub mod files_http`)

**Interfaces:**
- Consumes: Task 5; facts F21, F22, F23.
- Produces:

```rust
// crates/ferrobase-data/src/files/urls.rs
/// Why a signed URL is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrlRefusal { Expired, Invalid }
impl Files {
    /// The URL of the file: `<origin>/api/files/<id>`, with `?exp=<ms>&sig=<mac>` when `expires_at` is given.
    pub fn url(&self, id: &str, expires_at: Option<i64>) -> Result<String, DbError>;
    /// Checks a signed URL; gives its end. The MAC first; then the end against the clock.
    pub fn check_signature(&self, id: &str, exp: &str, sig: &str) -> Result<i64, UrlRefusal>;
}
// crates/ferrobase/src/files_http.rs
pub struct MasterFileKey(Weak<Auth>);
impl MasterFileKey { pub fn of(auth: &Arc<Auth>) -> MasterFileKey; }
impl ferrobase_data::files::FileUrlKey for MasterFileKey { /* MacLabel::FileUrl, read at each use; server_busy when gone */ }
```

**Rules (ruling 17):**
- The MAC is `key.file_url_mac(&[id.as_bytes(), exp_text.as_bytes()])`; `sig` is `BASE64URL_NOPAD` of its 32 bytes.
- `check_signature`: `id` must be `is_ulid` (else `Invalid`); `exp` must parse as `i64` and its decimal text must equal `exp` (so `+1`, `01`, `1.0`, ` 1` are `Invalid`); `sig` must decode to 32 bytes (else `Invalid`); `mac_eq` with the MAC of `(id, exp)` (else `Invalid`); then `exp <= now` is `Expired`. No read of the database in this function.
- `url` with `expires_at` gives the signed form; a key failure is the `DbError` of the key.
- `MasterFileKey` is `MasterTokenKey` (fact F23) with `MacLabel::FileUrl`.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; the clock is a `TestClock`.

- [ ] **Step 1: Write the failing tests.** In `file_service.rs` (the service of Task 5, origin `https://a.example`, id `test_id("f1")`, clock at `1_800_000_000_000`):
  - **S1 `a_signed_url_round_trip`:** `url(id, Some(clock + 60_000))` starts with `https://a.example/api/files/<id>?exp=1800000060000&sig=`; the `sig` has 43 characters; `check_signature(id, "1800000060000", sig)` gives `Ok(1800000060000)`; `url(id, None)` is `https://a.example/api/files/<id>`.
  - **S2 `each_change_is_refused`:** with S1's `sig`: another id → `Invalid`; `exp` `1800000060001` → `Invalid`; `exp` `+1800000060000`, `01800000060000` → `Invalid`; the `sig` with its last character changed → `Invalid`; the `sig` cut to 42 characters → `Invalid`; a `sig` of 44 characters → `Invalid`; the id `../x` → `Invalid`. The clock moved to `1800000060000`: the true URL → `Expired`. A key that gives other bytes (`[8; 32]`) on a second service over the same database → `Invalid` for the first service's URL.
  In `crates/ferrobase/tests/file_keys.rs` (a `TestAuth`, fact F27):
  - **K1 `the_key_is_the_file_url_sub_key`:** `MasterFileKey::of(auth.auth()).file_url_mac(&[b"a", b"1"])` equals `auth.auth().master().mac_key(MacLabel::FileUrl).mac(&[b"a", b"1"])` and differs from the `MacLabel::RouteToken` MAC of the same parts.
  - **K2 `a_rotation_changes_the_key`:** after a master key rotation (the op that `crates/ferrobase/tests/route_keys.rs` uses), the MAC differs; after a restart with the same key, it is equal.

- [ ] **Step 2: Add the names with wrong bodies** (`url` gives an empty text; `check_signature` gives `Ok(0)`; `file_url_mac` gives `[0; 32]`), run `cargo test -p ferrobase-data --test file_service` and `cargo test -p ferrobase --features test-support --test file_keys` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement.**

- [ ] **Step 4: Run** the two commands of Step 2 — Expected: PASS.

- [ ] **Step 5: The last commands**, then commit with the security checks in the body (S2: one text for one end; each change refused with no read; `mac_eq`; K1: the reserved sub-key of 1c; K2: a rotation ends each URL):

```bash
git add crates/ferrobase-data crates/ferrobase
git commit -m "files: signed URLs with the file-url sub-key of the master key"
```

## Stage D: settings and HTTP

### Task 7: The keys `files.*`

**Files:**
- Create: `crates/ferrobase/src/file_settings.rs`
- Modify: `crates/ferrobase/src/serve_settings.rs` (`registry_with`, `dev_registry`), `crates/ferrobase/src/lib.rs` (`Settings::files`, the resolve in the start), `crates/ferrobase/src/main.rs` (the `Settings` literals), `crates/ferrobase/tests/serve_settings.rs`, `crates/ferrobase/tests/config_cli.rs`

**Interfaces:**
- Consumes: Task 5 (`FileLimits`); fact F28, F29.
- Produces:

```rust
// crates/ferrobase/src/file_settings.rs
/// The settings of files (spec 6.1, ruling 23).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSettings { pub max_upload_mb: u64, pub url_minutes: u64, pub unattached_hours: u64, pub uploads: usize, pub uploads_per_user: usize }
impl Default for FileSettings { /* 100, 60, 24, 64, 8 */ }
impl FileSettings {
    pub const KEYS: &'static [KeySpec];   // files.maxUploadMb, files.urlMinutes, files.unattachedHours, files.uploads, files.uploadsPerUser; Place::Deployment
    pub fn resolve(layers: &Layers, registry: &Registry) -> anyhow::Result<FileSettings>;
    pub fn limits(&self) -> FileLimits;
}
```

**Rules:**
- Ranges: `maxUploadMb` 1 to 102 400; `urlMinutes` 1 to 10 080; `unattachedHours` 1 to 8 760; `uploads` 1 to 4 096; `uploadsPerUser` 1 to `uploads`. A value out of range or not an integer stops the start with the key, the value's source (`Source::describe`) and the range; the message holds no other value.
- `registry_with` chains `FileSettings::KEYS`; `dev_registry` ignores their env names (as for `SERVE_KEYS`); `Settings` gets `pub files: FileSettings`, set by `serve` from the layers and by `dev` to the default.
- No flag (ruling 23).

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase/tests/serve_settings.rs`:

```rust
#[test]
fn s8_the_keys_of_files() {
    let dir = tempfile::tempdir().unwrap();
    let start = config(dir.path(), "[files]\nmaxUploadMb = 5\nuploadsPerUser = 2\n");
    let registry = serve_settings::registry().unwrap();
    let layers = serve_settings::layers(dir.path(), None, None, &start).unwrap();
    layers.check(&registry).unwrap();
    let files = ferrobase::file_settings::FileSettings::resolve(&layers, &registry).unwrap();
    assert_eq!(files.max_upload_mb, 5);
    assert_eq!(files.uploads_per_user, 2);
    assert_eq!((files.url_minutes, files.unattached_hours, files.uploads), (60, 24, 64));
    assert_eq!(files.limits().max_upload_bytes, 5 * 1024 * 1024);
    let wrong = config(dir.path(), "[files]\nuploads = 4\nuploadsPerUser = 8\n");
    let layers = serve_settings::layers(dir.path(), None, None, &wrong).unwrap();
    let error = format!("{:#}", ferrobase::file_settings::FileSettings::resolve(&layers, &registry).unwrap_err());
    assert!(error.contains("files.uploadsPerUser") && error.contains("ferrobase.toml"), "{error}");
}
```

Change `s3_the_registry_holds_each_flag_of_serve_once` to `keys.len() == 44 + 26 + 8 + 9 + 5` with `assert_eq!(keys.iter().filter(|key| key.starts_with("files.")).count(), 5)`, and `x1_show_prints_each_key_with_its_source` of `config_cli.rs` to 92 lines.

- [ ] **Step 2: Add `FileSettings` with `KEYS` empty and `resolve` that gives the default**, run `cargo test -p ferrobase --test serve_settings --test config_cli` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement.**

- [ ] **Step 4: Run** `cargo test -p ferrobase --test serve_settings --test config_cli --test serve` — Expected: PASS.

- [ ] **Step 5: The last commands**, then commit:

```bash
git add crates/ferrobase
git commit -m "ferrobase: the keys of files"
```

### Task 8: Upload, `POST /api/files` **[Security]**

**Files:**
- Create: `crates/ferrobase/tests/common/files_scene.rs`, `crates/ferrobase/tests/files_upload.rs`
- Modify: `crates/ferrobase/src/files_http.rs`, `crates/ferrobase/src/routes_http.rs` (the helpers of fact F24 become `pub(crate)`; a function `caller_with(caller: &dyn RouteCaller, token, method) -> Result<RouteIdentity, Box<Response>>` that `caller_of` calls), `crates/ferrobase/Cargo.toml` (`percent-encoding.workspace = true`)

**Interfaces:**
- Consumes: Tasks 5 to 7; facts F24, F27.
- Produces:

```rust
// crates/ferrobase/src/files_http.rs
pub struct FileService { /* files, caller, slots, origin, clock, plain_http */ }
impl FileService {
    pub fn new(files: Box<dyn Fn() -> Option<Arc<Files>> + Send + Sync>, caller: Arc<dyn RouteCaller>, settings: &FileSettings, clock: Arc<dyn Clock>) -> FileService;
    pub fn with_plain_http(self, plain_http: PlainHttpPeers) -> FileService;
}
/// `POST /api/files`, `POST /api/files/sign`, `GET` and `HEAD /api/files/{id}`.
pub fn router(service: Arc<FileService>) -> Router;
```

`tests/common/files_scene.rs`:

```rust
pub struct Scene { pub auth: TestAuth, pub files: Arc<Files>, pub router: Router }
impl Scene {
    pub async fn start(settings: FileSettings) -> Scene;   // TestAuth with SCHEMA; Files at <data>/files with MasterFileKey
    pub async fn send(&self, request: axum::http::Request<axum::body::Body>) -> (u16, axum::http::HeaderMap, bytes::Bytes);
    pub async fn upload(&self, token: &str, name: &str, content_type: &str, bytes: &[u8]) -> (u16, serde_json::Value);
}
pub const SCHEMA: &str;   // format 6: app/notes { owner text, doc file (no limits), photo file public,
                          //   secret file with the field read rule owner == user }, rules: read {}, create {}, update {}, delete {};
                          // app/private_notes { owner text, doc file }, row rules: read owner == user, create {}, update {}, delete {}
```

**Rules (rulings 16, 22):**
- Order: `admit` (the throttle of the caller source, fact F24) → the bearer (none: 401 `invalid_token`) and its caller with the scope `write` → the plain HTTP rule → `Content-Length` over the limit: 413 at once (and `drain_later`) → `X-File-Name` (decode, `check_name`; else 400 `invalid_request` with the message of `check_name`) → a slot (else 429 `too_many_uploads`, `Retry-After: 1`) → a pump of the body frames into a channel of 4 chunks, with 30 s of the service clock between two frames (else the upload ends with 408 `upload_idle`) → `Files::put` with the owner = the caller → 200 `{id, size, type, name}`.
- The slots: a count for each user and one in all, in a `Mutex`; a guard value gives its slot back on drop (also when the request is dropped); a user entry at 0 is removed.
- `PutError::TooLarge { limit }` is 413 `{"error": {"code": "too_large", "message": …, "limit": <bytes>}}`; `Cut` is 400 `upload_cut`; `Invalid` is 400 `invalid_request`; `Storage` is 500 `server_error` with a log line that holds the id of the request and no name.
- Each answer of the router has `X-Content-Type-Options: nosniff`; an error answer has `Cache-Control: no-store` (as `finish` of fact F24).

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; the clock is the `TestClock` of `TestAuth`; a held body is a channel body that the test fills.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase/tests/files_upload.rs` with the scene (settings: `max_upload_mb: 1`, `uploads: 2`, `uploads_per_user: 1`):
  - **U1 `an_upload_gives_its_row`:** a member signs in; `upload(token, "a%20b.txt", "text/plain", b"hello")` gives 200 `{"id": <ulid>, "size": 5, "type": "text/plain", "name": "a b.txt"}`; `files.get(id)` has `owner: Some(<user id>)`, `attached_at: None`.
  - **U2 `no_bearer_and_a_read_only_token`:** no `Authorization`: 401 `invalid_token`; an API token with `["read"]` (fact F27): 403 `insufficient_scope`; no `_files` row exists after (count the rows with `auth.database().read_for_tests`: 0; the twin: 1 after U1's upload).
  - **U3 `over_the_limit`:** `Content-Length: 2097152` and an empty body: 413 `too_large` with `limit` 1 048 576 at once; a chunked body (no `Content-Length`, `Body::from_stream` of two chunks of 600 KiB) is 413 `too_large`; after both, `<data>/files/tmp` is empty and no `_files` row exists.
  - **U4 `the_name_header`:** `X-File-Name: %FF` and `X-File-Name: a%0Ab` each give 400 `invalid_request`; no header gives the name `file`.
  - **U5 `the_slots`:** a held upload of user A (a channel body: send one chunk, keep the sender) holds A's slot: a second upload of A is 429 `too_many_uploads` with `Retry-After: 1`; an upload of user B passes (the twin); a held upload of B and one of C (the total of 2) make an upload of D 429. Drop the senders: the held uploads end (`upload_cut`), and a new upload of A passes.
  - **U6 `an_idle_upload_ends`:** a held upload of A (one chunk sent); move the clock of the scene by 30 s (`auth.clock().advance`); the answer is 408 `upload_idle`; no row, `tmp` is empty.
  - **U7 `nosniff_and_no_store`:** each answer of U1 to U4 has `x-content-type-options: nosniff`; each error answer has `cache-control: no-store`.

- [ ] **Step 2: Add the router with a handler that answers 501 to each request**, run `cargo test -p ferrobase --features test-support --test files_upload` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement.**

- [ ] **Step 4: Run** `cargo test -p ferrobase --features test-support --test files_upload --test routes_http --test route_keys` — Expected: PASS.

- [ ] **Step 5: The last commands**, then commit with the security checks in the body (U2: bearer and `write` scope; U3: the limit with and without `Content-Length`; U4: the name; U5: the slots; U6: an idle upload ends):

```bash
git add crates/ferrobase
git commit -m "files: the upload route"
```

### Task 9: Download, `GET` and `HEAD /api/files/{id}` **[Security]**

**Files:**
- Create: `crates/ferrobase/tests/files_download.rs`
- Modify: `crates/ferrobase/src/files_http.rs`, `crates/ferrobase/tests/common/files_scene.rs` (a helper `attach(user, field, file) -> record id` that writes a note with `auth.database().write`)

**Interfaces:**
- Consumes: Tasks 4, 5, 6, 8; fact F8.
- Produces: `pub(crate) async fn can_read(database: &Database, user: &User, record: &FileRecord) -> Result<bool, QueryError>` (ruling 19, on `spawn_blocking`); the `GET`/`HEAD` handler.

**Rules (rulings 15, 17, 19, 20; spec 6.1, 6.3):**
- Order: `admit` → the id must be `is_ulid` (else 404) → with `exp` and `sig` in the query: `check_signature` (403 `url_expired` / `invalid_signature`), then the row (404 when none) → else with a bearer: the caller with the scope `read`, the row, `can_read` (404 when false) → else (no bearer) the row must be `public` and attached (else 404).
- Headers of a 200 and a 206: `Content-Type` (the stored type), `Content-Length`, `ETag: "<hash>"`, `Accept-Ranges: bytes`, `X-Content-Type-Options: nosniff`, `Content-Security-Policy: sandbox; default-src 'none'`, `Content-Disposition` (`inline` when `inline_type`, else `attachment`; with the name as in ruling 16), `Cache-Control` by ruling 20 (the seconds of a signed URL are `(exp - now) / 1000`, at least 0).
- `If-None-Match` that holds the ETag gives 304 with the `ETag` and no body. `Range: bytes=a-b`, `bytes=a-` and `bytes=-n` give 206 with `Content-Range: bytes a-b/size`; a list of more ranges gives 200; a range that starts at or after the size gives 416 with `Content-Range: bytes */size`; a range text that does not parse is ignored (200). `HEAD` gives the headers of `GET` and no body.
- The body is the `BlobStream` sent through a channel (the form of `streamed` in `routes_http.rs`); a blob that is missing for a row is 500 `server_error` and a log line with the id and the hash.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; the clock is the `TestClock`.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase/tests/files_download.rs` (users A and B, members; each signed in):
  - **D1 `the_owner_reads_an_unattached_file`:** A uploads `hello` (`text/plain`); A's `GET` gives 200, the bytes, `content-type: text/plain`, `etag: "<hash>"`, `cache-control: private, no-cache`, `content-disposition` that starts with `inline`, `content-security-policy: sandbox; default-src 'none'`, `x-content-type-options: nosniff`. B's `GET` gives 404 `not_found`, the same answer (status, code and message) as a `GET` of `test_id("none")`.
  - **D2 `the_read_rules_of_the_record`:** A attaches the file to `doc` of a note: B's `GET` gives 200 (the read rule is `{}`). A second file in `secret` (read rule: owner == user): A gets 200, B gets 404 (the hidden field hides the file). A third note in the collection `private_notes` (read rule `owner == user`) holds a file: B gets 404, A gets 200.
  - **D3 `html_and_svg_are_attachments`:** A uploads `<!DOCTYPE html><html><script>x</script></html>` with `text/html`, and the SVG of fact B2 with `image/svg+xml`: each `GET` has `content-disposition` that starts with `attachment`, and the CSP and `nosniff` headers.
  - **D4 `a_signed_url`:** `files.url(id, Some(now + 60_000))` of a file of A attached to `secret`: a request with no bearer to its path and query gives 200 and `cache-control: private, max-age=60`; with `exp` changed: 403 `invalid_signature`; the clock moved 60 s: 403 `url_expired`.
  - **D5 `a_public_file`:** a file attached to `photo` (public): a `GET` with no bearer gives 200 and `cache-control: public, max-age=31536000, immutable`. The same file before the attach: 404 with no bearer.
  - **D6 `ranges_and_conditions`:** a file of `0123456789`: `Range: bytes=2-4` gives 206, `234`, `content-range: bytes 2-4/10`; `bytes=7-` gives `789`; `bytes=-2` gives `89`; `bytes=0-1,4-5` gives 200 and all bytes; `bytes=10-` gives 416 with `content-range: bytes */10`; `If-None-Match` with the ETag gives 304 and an empty body; `HEAD` gives 200, `content-length: 10` and an empty body.
  - **D7 `a_deleted_record_hides_the_file`:** A deletes the note of D2: A's `GET` of the file gives 404.

- [ ] **Step 2: Add the handler with an answer of 404 for each request**, run `cargo test -p ferrobase --features test-support --test files_download` — Expected: FAIL on the assertions (the twins of 404 pass).

- [ ] **Step 3: Implement.**

- [ ] **Step 4: Run** `cargo test -p ferrobase --features test-support --test files_download --test files_upload` — Expected: PASS.

- [ ] **Step 5: The last commands**, then commit with the security checks in the body (D1: one answer for a hidden and a missing file; D2: the row rule and the field read rule; D3: attachments and the sandbox; D4: the signature first; D5: public only when attached to a public field):

```bash
git add crates/ferrobase
git commit -m "files: the download route with the read rules of the record"
```

### Task 10: `POST /api/files/sign` **[Security]**

**Files:**
- Create: `crates/ferrobase/tests/files_sign.rs`
- Modify: `crates/ferrobase/src/files_http.rs`

**Interfaces:**
- Consumes: Tasks 6, 8, 9 (`can_read`).
- Produces: the sign handler.

**Rules (ruling 21):**
- A bearer with the scope `read`; the body is JSON `{"ids": [...]}` of at most 16 KiB, with `#[serde(deny_unknown_fields)]`; 1 to 100 ids (else 400 `invalid_request`); an id that is not a ULID is left out, as an id that the caller cannot read.
- `expiresAt` = now + `files.urlMinutes`; each readable id gets `files.url(id, Some(expiresAt))`, a public attached file `files.url(id, None)`.
- The reads of the records are grouped by collection: one `query_ids` for each collection (at most 100 ids in all).

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; the clock is the `TestClock`.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase/tests/files_sign.rs`:
  - **G1 `sign_gives_the_readable_ids_only`:** A has file 1 (attached to `doc`), file 2 (attached to `secret` of A), file 3 (public, attached to `photo`). B asks `{"ids": [1, 2, 3, test_id("none"), "x"]}`: the answer has `urls` with exactly the keys 1 and 3; the URL of 1 has `exp=` and `sig=`, the URL of 3 has no `?`; `expiresAt` is now + 60 min. A request with no bearer to the URL of 1 gives 200 (Task 9).
  - **G2 `limits_of_the_request`:** 101 ids, 0 ids, an unknown key `{"ids": [], "x": 1}` and a body of 17 KiB: each 400 `invalid_request`. No bearer: 401. An API token with `["write"]` only: 403 `insufficient_scope`.
  - **G3 `a_url_after_the_access_ends`:** B signs file 1; A sets `doc` of the note to null (the file is freed): the signed URL gives 404 (the row is gone); B signs again: `urls` is empty.

- [ ] **Step 2: Add the handler with the answer `{"urls": {}, "expiresAt": 0}`**, run `cargo test -p ferrobase --features test-support --test files_sign` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement.**

- [ ] **Step 4: Run** `cargo test -p ferrobase --features test-support --test files_sign --test files_download` — Expected: PASS.

- [ ] **Step 5: The last commands**, then commit with the security checks in the body (G1: only readable ids, one answer for hidden and missing; G2: the limits of the request; G3: a freed file ends its URLs):

```bash
git add crates/ferrobase
git commit -m "files: signed URLs for a list of files"
```

### Task 11: The service in `serve` and `dev`, and the trim

**Files:**
- Create: `crates/ferrobase/tests/files_serve.rs`
- Modify: `crates/ferrobase/src/backend.rs` (`Backend::files`; `Files::open` after `open_auth`; `FilesOp::SweepRefs` and `Files::sweep` after the migrations), `crates/ferrobase/src/lib.rs` (the files router merged beside the routes; the trim task), `crates/ferrobase/src/dev/session.rs` (the router of `dev`), `crates/ferrobase/src/files_http.rs` (`start_trim`)

**Interfaces:**
- Consumes: Tasks 3 to 10; facts F25, F26.
- Produces: `Backend { …, files: Arc<Files> }`; `pub fn start_trim(files: &Arc<Files>, clock: Arc<dyn Clock>) -> tokio::task::JoinHandle<()>` (holds a `Weak`, runs `trim` each hour of `clock`, logs the counts at `debug` and an error at `warn`, ends when the service is gone).

**Rules:**
- `finish_backend` opens `Files` at `<data>/files` with `MasterFileKey::of(&service)`, `settings.files.limits()` and `service.settings().public_origin()`, runs `database.files(FilesOp::SweepRefs)` and `files.sweep()` before it returns (ruling 26), and gives `files` in `Backend`. A failure stops the start as the other steps do.
- `serve` merges `files_http::router` with the route router (fact F25), with `AuthRouteCaller::of(&auth)` and the system clock; `dev` merges it in `router_on` with `with_plain_http` (fact F25). Each calls `start_trim`.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; a child process is waited for on its ready line and its exit, with `HANG_GUARD` on the failure path.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase/tests/files_serve.rs` (start `serve` on a fixture app with `start_app` of `tests/common`, fact F23 of 1e-1; read `crates/ferrobase/tests/serve.rs` for the form):
  - **W1 `the_routes_are_served`:** after the ready line, `POST /api/files` with no bearer gives 401 `invalid_token` (not the 404 of `/api/{*rest}`) with `x-content-type-options: nosniff`; `GET /api/files/<test_id("none")>` gives 404 `not_found`; `POST /api/files/sign` with no bearer gives 401.
  - **W2 `a_start_empties_tmp`:** before the start, write `<data>/files/tmp/left` (make the directories with mode 0700); after the ready line, the file is gone.
  In `crates/ferrobase/tests/dev_backend.rs` (it starts a `DevSession` in the process; read it first), add **W3 `dev_serves_the_files_routes`:** `POST /api/files` with no bearer to the session's router gives 401 `invalid_token`.

- [ ] **Step 2: Run** `cargo test -p ferrobase --features test-support --test files_serve --test dev_backend` — Expected: FAIL on the assertions (404 from `/api/{*rest}`; the file in `tmp` stays).

- [ ] **Step 3: Implement.**

- [ ] **Step 4: Run** `cargo test -p ferrobase --features test-support --test files_serve --test serve --test dev_backend` — Expected: PASS.

- [ ] **Step 5: The last commands**, then commit:

```bash
git add crates/ferrobase
git commit -m "ferrobase: serve and dev give the files routes and trim the files"
```

## Stage E: server code

### Task 12: The primitive `files` of server code **[Security]**

**Files:**
- Create: `crates/ferrobase-js/src/files.rs`, `crates/ferrobase-js/src/web/files.js`, `crates/ferrobase-js/tests/files.rs`
- Modify: `crates/ferrobase-js/src/side.rs` (four kinds, `SideContext::files`), `crates/ferrobase-js/src/shared.rs` (`side_context`), `crates/ferrobase-js/src/pool.rs` (`attach_files`, `files()`), `crates/ferrobase-js/src/web.rs` (`web/files.js` after `fetch.js`), `crates/ferrobase-js/src/server_module.js` (`export const files`), `crates/ferrobase-js/src/lib.rs`, `crates/ferrobase/src/backend.rs` (`pool.attach_files(files.clone())`), `client/src/server.d.ts`

**Interfaces:**
- Consumes: Tasks 5 and 6; facts F30 to F34.
- Produces: `Pool::attach_files(&self, files: Arc<ferrobase_data::files::Files>)`; `SideKind::{FilesPut, FilesGet, FilesUrl, FilesDelete}` with the ops `files.put`, `files.get`, `files.url`, `files.delete`; the export:

```js
export const files = ObjectFreeze({ put: filesPut, get: filesGet, url: filesUrl, delete: filesDelete })
```

and in `client/src/server.d.ts`:

```ts
    export interface StoredFile { readonly id: string; readonly size: number; readonly type: string; readonly name: string; readonly createdAt: number }
    export const files: {
        put(body: BodyInit, options?: { readonly name?: string; readonly type?: string }): Promise<StoredFile>
        get(id: string): Promise<{ file: StoredFile; body: ReadableStream<Uint8Array> }>
        url(id: string, options?: { readonly minutes?: number }): Promise<string>
        delete(id: string): Promise<true>
    }
```

**Rules (ruling 25):**
- JS: each function first runs `checkTimers('files.<name>')` (fact F32). `put`: `extractBody(body)` (a stream goes through `body.outgoing` and `pipeToOutgoing`, bytes go with `native.requestBytes`, as `fetchRequest` does); `name` and `type` are own data properties of the options only (as `ownOption` of `tokens`), strings, else a `TypeError`. `get`: the answer `{file, stream}` gives `{ file, body: incomingStream(stream) }`. `url`: `minutes` is an integer 1 to 10 080 or absent. Each request is `sideRequest('files.<name>', newSideHandle(), fields)` with primitive fields only.
- Rust (`files.rs`): with no `Files` attached, each is `unavailable_here` ("files need a server with a data directory"). `put` takes the body (`take_body` for a stream id, else the bytes as one chunk) into a channel and calls `Files::put` with `owner: None`; the answers map `TooLarge` to `too_large` (with the limit in the message), `Cut` to `upload_cut`, `Invalid` to `invalid_request`. `get` opens the blob and adds an `Incoming` filled by a task that reads the `BlobStream` (`limit` = the size); a missing row is `not_found`. `url` uses `Files::url(id, Some(now + minutes))` for a row that exists (else `not_found`), or with no `exp` for a public attached file. `delete` maps to `delete_unattached`. Each kind `waits_on_a_peer()` (the writer scope refuses it, fact F30).
- No name, type or byte of a file goes into a log line.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; the clock is a `TestClock`; the pool has a held timer.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase-js/tests/files.rs` (the form of `kv.rs`, fact F33; the schema of format 6 with `notes { doc: file }`; `Files::open` at `<dir>/files` with a test key, `max_upload_bytes: 1024`, origin `https://a.example`; `pool.attach_files(files.clone())`; jobs in the code under test):
  - **J1 `put_and_get`:** a job `files.put('hello', { name: 'a.txt', type: 'text/plain' })` returns `{id, size: 5, type: 'text/plain', name: 'a.txt', createdAt}`; the row has `owner: None`. A job `const { file, body } = await files.get(id); return [file.size, await new Response(body).text()]` returns `[5, "hello"]`.
  - **J2 `put_a_stream_and_the_limit`:** `files.put(new ReadableStream({ start(c) { c.enqueue(new Uint8Array(600)); c.enqueue(new Uint8Array(600)); c.close() } }))` throws a `FerrobaseError` with the code `too_large`; no row exists after.
  - **J3 `url_and_delete`:** `files.url(id, { minutes: 5 })` returns a text that starts with `https://a.example/api/files/<id>?exp=`, and the test's `Files::check_signature` (Rust) accepts its `exp` and `sig`; `files.url(id, { minutes: 0 })` throws a `TypeError`. `files.delete(id)` returns `true`; `files.get(id)` then throws `not_found`. A file attached by `db.create('notes', { doc: id })` in the job: `files.delete(id)` throws `conflict`.
  - **J4 `not_in_a_transaction_a_hook_or_the_load`:** `db.transaction(async (tx) => files.put('x'))` throws `unavailable_here`; a `before` hook that calls `files.url` gives `unavailable_here`; a module that calls `files.put('x')` at its load fails its load with `unavailable_here`.
  - **J5 `the_request_has_no_prototype`:** the job sets `Object.prototype.toJSON = () => ({ op: 'files.delete', h: 1, id: 'other' })` and `Array.prototype.toJSON` before `files.put('hello', { name: 'a.txt' })`: the row's name is `a.txt` and no other row is touched (the twin: without the change the result is the same; the test of `kv.rs` that does this is the model).
  - **J6 `no_files_service`:** a pool with no `attach_files`: `files.put('x')` throws `unavailable_here`.

- [ ] **Step 2: Add the kinds that answer `unavailable_here` and the JS export that calls them**, run `cargo test -p ferrobase-js --features test-support --test files` — Expected: FAIL on the assertions (J4 and J6 pass; they hold the rules).

- [ ] **Step 3: Implement**, and `pool.attach_files(files.clone())` in `finish_backend` next to `attach_token_key` (fact F26).

- [ ] **Step 4: Run** `cargo test -p ferrobase-js --features test-support --test files --test fetch --test side_requests --test kv`, `cargo test -p ferrobase-js --lib` (the test of `web.rs` that reads the top-level names), `pnpm --dir client typecheck`, `pnpm --dir client exec vitest run tests/server-types.test.ts` — Expected: PASS.

- [ ] **Step 5: The last commands**, then commit with the security checks in the body (J5: null-prototype requests; J2: the upload limit for server code; J4: no files call holds the writer; J3: a delete of an attached file is refused):

```bash
git add crates/ferrobase-js crates/ferrobase client
git commit -m "js: the files primitive of server code"
```

## Stage F: the end

### Task 13: The documents and the full suites

**Files:**
- Modify: `README.md` (a section "Files": the field `file()`, upload, download, signed URLs, public fields, the keys `files.*`, the trim, `files` of server code), `crates/ferrobase/tests/readme.rs` (the section exists and names `POST /api/files`, `/api/files/sign`, `files.maxUploadMb` and `files.put`), `docs/specs/2026-12-12-services-1e-design.md` (status: 1e-2 built; a section 6.5 "Changes made during the build" with each ruling of this plan that changed the text of section 6: rulings 2, 8, 13, 14, 15, 17, 21, 22, 23, 25), `docs/specs/2026-11-30-ferrobase-design.md` (the "Files" line of section 4 points to spec section 6; the 1e row of section 12 says "1e-1 and 1e-2 built")

**Interfaces:**
- Consumes: each task.
- Produces: no new name.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; `HANG_GUARD` only on a failure path.

- [ ] **Step 1: Write the failing README test** in `readme.rs`, run `cargo test -p ferrobase --test readme` — Expected: FAIL on the assertion. Write the README section and the spec changes. Run again — Expected: PASS.

- [ ] **Step 2: The full suites, one time.** `cargo test --workspace` and `cargo test --workspace --features ferrobase-js/test-support,ferrobase/test-support,ferrobase-auth/test-support,ferrobase-config/test-support`, `pnpm --dir client test`, `pnpm --dir client typecheck`, then the three clippy commands and `cargo fmt --all --check` of the Global Constraints. Each must pass. A failure is fixed at its root cause (Global Constraints).

- [ ] **Step 3: Commit:**

```bash
git add README.md crates docs
git commit -m "docs: the files of part 1e-2"
```

## After the last task

Report to the owner: what is proved (the tests of each task), the six items of "For the owner", and what is not proved: a real browser that shows a signed `<img src>` (the e2e of the example app does not use files yet), a disk that fills during an upload (the error path is `Storage`, with no test), and the speed of the settle on a commit that changes many rows of file collections.

## Self-review record

- Spec coverage: 6.1 field type (Tasks 1, 2), blobs (Task 5), upload (Task 8), attach (Task 4), download and signed URLs and sign (Tasks 6, 9, 10), the MAC (Task 6), ranges, ETag, `Cache-Control` (Task 9), trim (Tasks 3, 5, 11), server code (Task 12); 6.2 tables (Task 3; `_file_trash` added by ruling 13); 6.3 headers (Task 9), path (Task 5 B1), slots (Task 8 U5), `not_found` (Task 9 D1, Task 10 G1), `mac_eq` (Task 6); 6.4 each test: one blob for two uploads (P2), a crash leaves no row (P5), another user's file (A2), a read rule hides (D2), a hidden field hides (D2), a signed URL after its end or changed (S2, D4), HTML as an attachment with the sandbox (D3), over the limit with no `Content-Length` (U3), the trim (P7, R4), a range (D6, P8). Spec section 13 items 4 to 7: `file` and format 6 (Tasks 1, 2), the layout `files/sha256/aa/bb/<hash>` (Task 5 B1), the HTTP shape `/api/files`, `X-File-Name`, `exp`, `sig` (Tasks 8, 9), HMAC-SHA-256 over id and end (Task 6).
- Names: the table "Names that the tasks share" was checked against each task's Interfaces block: `Database::files(FilesOp)`, `Files::open(root, database, key, limits, origin)`, `Files::url(id, Option<i64>)`, `Files::check_signature(id, exp, sig)`, `FileService::new(files, caller, &FileSettings, clock)`, `Pool::attach_files`.
- The Review Focus lines each have a test: A2; A4/A5; P3/P4/P6/U3/U6; B1; S2/A7.
- No placeholder: each step names its test, its command and its expected result; the tests that a task writes in prose list each assertion with its value.
