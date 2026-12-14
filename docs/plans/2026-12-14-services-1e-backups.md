# Services Part 1e-6: Backups Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A deployment makes consistent backup sets of its database (with the SQLite online backup API, while the writer goes on), of its blobs (a shared, content-addressed pool) and of the registered backup parts, to a local directory or to an S3 bucket (encrypted with XChaCha20-Poly1305 STREAM and a key from the env); `serve` makes a database-only set before each start that runs a pending migration; `backup.schedule` makes scheduled sets; `ferrobase backup now|list|restore|new-key` are the commands; a restore checks every hash before it replaces anything and gives the database a new id.

**Architecture:** A new crate `ferrobase-backup` holds the backup key and the encrypted file format, the database copy, the manifest and the set id, the registry of backup parts, the two targets (local and S3), the set writer, the prune and the restore. It depends on `ferrobase-data` and `ferrobase-s3` only of the workspace. `ferrobase-s3` gets named objects and a list operation (and its test server gets the list). `ferrobase-config` gets one allowed env name. `ferrobase-auth` gets a hook for control ops of the binary and a read-only check of a master key against a database file. `ferrobase-data` exports the blob page query and a hold of the sweep. The binary holds the keys, the pre-migration step of the start, the scheduled service, the control ops and the commands.

**Tech Stack:** Rust (edition 2024, workspace `rust-version` 1.97), `rusqlite` 0.37 with the new feature `backup`, `chacha20poly1305` 0.11 (workspace), `aead-stream` =0.6.0 (new; the STREAM construction, fact F3), `hmac` 0.13 and `sha2` 0.11 (workspace), `ferrobase-s3` (the S3 client of 1e-5), `ferrobase_js::CronSpec` (the cron text of 3b), `tokio`.

**Spec:** `docs/specs/2026-12-12-services-1e-design.md`, section 10 (binding). An executor also reads sections 3, 5.5, 5.8 (the keys and secrets of 1e-1), 6.5 and 9.1 (the files and the S3 store), 7.1 and 8.1 (the owned clients, the logs and Sentry), 12 (rulings 28 to 31), 13 (item 9: the encryption and the manifest format 1, approved and binding) and 14. Facts: `docs/plans/2026-12-14-services-1e-backups-facts.md` (cited as "fact F<n>" and "fact B<n>"). The model of form: `docs/plans/2026-12-14-services-1e-s3.md`.

## Rulings of this plan

Format: `Ruling: <what> — <why> — <cost if wrong>`. Spec rulings 28 to 31 and spec section 13 item 9 apply; these add the details of the plan.

1. Ruling: a new crate `ferrobase-backup` holds the work of a set: `key` (the backup key), `sealed` (the encrypted file format), `copy` (the database copy), `manifest` (format 1 and the set id), `parts` (the registry of backup parts), `target` (the local and the S3 target), `writer` (one set), `prune`, `restore`. Of the workspace it depends on `ferrobase-data` and `ferrobase-s3` only. The binary holds the keys, the start step, the service, the control ops and the commands — the S3 crate and the data core stay free of backup rules; each piece has fast tests of its own — one more crate.
2. Ruling: STREAM comes from the crate `aead-stream` =0.6.0 (`EncryptorBE32`, `DecryptorBE32` over `chacha20poly1305::XChaCha20Poly1305`), not from a feature of `aead`: `aead` 0.6.1 has no `stream` feature (fact F3). It is fetched one time in Task 1 — the approved form is "XChaCha20-Poly1305 STREAM"; the STREAM of RustCrypto moved to this crate in 0.6 — one more crate (`no_std`, no `unsafe`, fact F4); spec section 14 is corrected in Task 12.
3. Ruling: the backup key is the env name `FERROBASE_BACKUP_KEY` (the process env or the `.env` file of `--env-file`, as `FERROBASE_SECRET_KEY` of 1c), base64url with no padding of exactly 32 bytes. It is NOT a key of the registry and NOT a secret of `_secrets` (spec 10: "from the env only"): the registry allows that one env name (`Registry::allow_env_name`, Task 8), so the section `backup` does not refuse it. In memory it is `Zeroizing<[u8; 32]>`; `Debug` prints `BackupKey(..)`. Two sub-keys come from it with HMAC-SHA-256: the encryption key = `HMAC(K, "ferrobase/1/backup/encrypt")` (32 bytes) and the check value = the first 16 bytes of `HMAC(K, "ferrobase/1/backup/check")`. A key that is not base64url of 32 bytes is refused with a message that names the env name and never holds the text — spec 10 and ruling 29; one key, two separate uses (encryption and the check of the key) — a lost key loses each S3 set (the README says so).
4. Ruling: the encrypted file format, version 1 (each object of an S3 set and of the S3 pool). A header of 40 bytes: the magic `FBBK` (4 bytes), the version byte `0x01`, the check value (16 bytes, ruling 3), the nonce prefix (19 random bytes from the OS). Then the chunks of STREAM BE32: each plaintext chunk is 65 536 bytes and is 65 552 bytes encrypted; the last chunk has 0 to 65 536 bytes and the flag "last"; a file of 0 bytes is one empty last chunk; a file whose length is a multiple of 65 536 ends with a full last chunk (the writer holds one chunk back). The associated data of each chunk is the header (40 bytes), then the bytes `ferrobase/1/backup/`, then the name of the object (`<set id>/<file>` for a file of a set, `blob/<hash>` for a blob of the pool), so a chunk, a header or an object cannot move to another place. The reader refuses: a short header, another magic or version, a check value that is not the check value of the key (`wrong_key`, checked before any decrypt), a chunk that does not open, a file that ends with no last chunk, and bytes after the last chunk. Memory: at most two encrypted chunks (the reader looks one chunk ahead to know the last) — spec 10 ("chunks of 64 KiB") and section 13 item 9 — a stored format (see "For the owner").
5. Ruling: a local set is not encrypted (spec 10). Its files are written with mode 0600 in directories of mode 0700 (the umask of the process is 077, fact F15). A local target root that another user owns, or that the group or others can write, is refused — the disk of the data — a backup directory on a shared disk is the operator's choice.
6. Ruling: the database copy (`copy::copy_database`). The source is a connection of its own (`connection::open_with_flags(READ_ONLY | NO_MUTEX)` of `<data>/db/data.sqlite`, fact F10), except the pre-migration copy (ruling 11), whose source is the writer connection. The destination is a new file in the work directory of the target, opened with `connection::open` after a `create_new` check. `Backup::new(&source, &mut dest)` (main to main, the constant names of rusqlite: no SQL text is built). Steps of `COPY_STEP_PAGES` = 1 000 pages. After each step the copy checks its cancel flag (`AtomicBool`, the stop of the server). `Busy` or `Locked`: the pacer waits (production: 10 ms; tests: a counting pacer with no wait) and tries again, at most `BUSY_TRIES` = 3 000 times in a row, then `BackupError::Busy`. A step whose `remaining` is larger than the `remaining` of the step before is a restart (another connection wrote, fact F7); after `RESTARTS_BEFORE_WHOLE` = 4 restarts the rest is one `step(-1)`, which holds one read of the source for the copy (in WAL mode the writer goes on; a checkpoint waits). Then on the destination: `PRAGMA integrity_check(16)` must give the one row `ok` (else `BackupError::Integrity`), `PRAGMA journal_mode = DELETE` (so the file needs no `-wal`, fact B5), the close, `sync_all` of the file, and its SHA-256 and length with a streamed read of 64 KiB chunks — spec 10 and ruling 28 ("steps of 1 000 pages, so the writer goes on … checked with `PRAGMA integrity_check` before it counts") — a database that is written without a pause for longer than four copies of it gets one long read at the end.
7. Ruling: a set has the id `<UTC time>-<kind>-<8 hex>`: the time as `YYYYMMDDTHHMMSSZ` of the clock of the database, the kind (`pre-migration`, `scheduled`, `manual`), and 4 random bytes in lower-case hex. A set id is checked by its form (`^[0-9]{8}T[0-9]{6}Z-(pre-migration|scheduled|manual)-[0-9a-f]{8}$`) wherever one is read (a manifest, a list, an argument) — ids sort by time as text; the random part keeps two sets of one second apart — a stored name (see "For the owner").
8. Ruling: the layout of a target. Below its root (a local directory, or the prefix `backup.s3.prefix` of the bucket): `sets/<id>/db.sqlite`, `sets/<id>/blobs.txt`, `sets/<id>/parts/<name>`, `sets/<id>/manifest.json`, `sets/<id>/seal`, and the pool `blobs/sha256/<h[0..2]>/<h[2..4]>/<hash>` (the layout of the files store, spec ruling 16). A local target also has `tmp/` (the temp files of `LocalBlobs`) and `lock`. `blobs.txt` is the sorted list of the hashes of the set, one per line (64 lower-case hex and `\n`), so no list of hashes is in memory (ruling 15). On S3 each object but `seal` is in the encrypted format; the name of a pool object is the SHA-256 of the plain bytes — one layout for both targets; the blob name of the files store — the bucket owner can see whether a known file is in the pool (see "For the owner").
9. Ruling: a set counts only when its `seal` exists. The writer writes, in this order: the database copy (after its integrity check), each blob that the pool does not have (each checked by its SHA-256 as it is read from the store), each part, `blobs.txt`, `manifest.json`, and last `seal` (the text `sha256:<hex of the stored bytes of manifest.json>\n`). A local file is written to `tmp/`, synced, renamed, and its directory synced; an S3 object is one PUT (or a multipart upload of `ferrobase-s3`), which S3 makes visible whole. A set with no seal is a crash leftover: no list shows it, no restore takes it, and the next prune deletes it — "a set counts only after integrity_check and all hashes" (the brief) — a crash between the last blob and the seal costs a new set.
10. Ruling: the manifest, format 1. A JSON object with these members, in this order: `format` (1), `id`, `kind`, `at` (ms since the epoch, UTC, the clock of the database), `binary` (the version of the `ferrobase` binary), `schemaVersion` (the schema version that the server serves; `null` for a pre-migration set and for a set of the direct path, which load no app), `databaseId` (16 lower-case hex of the `_meta('database_id')` of the copy), `encrypted` (bool), `keyCheck` (32 lower-case hex of the check value of ruling 3, or `null` for a local set), `parts` (an array of `{name, bytes, sha256}` for `db.sqlite`, `blobs.txt` and each `parts/<name>`; `blobs.txt` also has `count`), `blobBytes` (the sum of the blob sizes of the set). A reader refuses another `format`, an unknown member, a missing member, a part name that is not one of these forms, a hash that is not 64 lower-case hex, and more than 64 parts — spec 10 ("format 1, the binary version, the schema version, the database id, the time, the kind, the SHA-256 of each part") and the check value of spec 10 — the members beyond the spec's list are `id`, `encrypted`, `keyCheck`, the sizes, `count` and `blobBytes` (see "For the owner").
11. Ruling: the pre-migration set. In `after_open` (fact F13), inside the same `with_writer` closure that runs `up_with` and before it: `ferrobase_migrate::status` (a pure read); when a migration is pending and at least one migration is applied (a new database has nothing to keep), the writer connection is the source of a database-only set of the kind `pre-migration` in `<data>/backups/pre-migration/`, then the prune keeps the last 3 sets there, then `up_with` runs. Each step is synchronous on the writer thread, inside the start that holds the data-directory lock (never `spawn_blocking`). A failure of the set stops the start before any migration statement (`StartFailure::Unchanged`, the message `backup_failed: the set before the migrations failed; no migration ran`). Only `serve` does this; `dev`, `test-server` and `ferrobase migrate up` do not — spec 10 ("before a start runs a pending migration, `serve` makes a database-only set … keeps the last 3"); the writer is idle at that point, so the copy is a plain copy of a still database — a disk that is full stops a start that has a pending migration (the message says to free space).
12. Ruling: what a set may hold. The database file (`<data>/db/data.sqlite`, by the copy), the blobs that `_files.hash` and `_file_thumbs.thumb_hash` of the COPY name (the query of `FilesOp::BlobPage`, run on the copy: `files::blob_page_on`, Task 3), and the files that the registered parts write. Never `secret.key`, `.env`, `ferrobase.toml`, `lock`, `logs.sqlite` (spec 10), `captured-mail.jsonl`, `build/`, `cache/` or the update store: the writer never walks the data directory, so no other file can enter a set. A part name is `^[a-z][a-z0-9_-]{0,31}$`, its place in the data directory is a relative path of plain segments that is not below `db/` or `files/` and is none of the files above; `BackupParts::register` refuses another — spec 10 and 1c section 10 — none.
13. Ruling: backup parts. `BackupParts::register(name, source: Arc<dyn BackupSource>)` where `BackupSource { fn place(&self) -> &Path; fn snapshot(&self, out: &mut std::fs::File) -> io::Result<()>; }`: at a backup the part writes one consistent file of its data into `out` (it makes its own copy); at a restore the file goes to `<data>/<place>`. The binary makes the list in one function (`backup_parts()`), which `serve` and `ferrobase backup restore` both call, so a restore with no server knows the parts. Today the list is empty (no part of the workspace keeps data out of the main database: part 2d registers the Yjs store when it keeps one); the tests register a probe part — spec 10 ("`BackupParts::register(name, source)`") — a part that keeps more than one file packs them itself.
14. Ruling: the blobs of a scheduled or manual set. The writer holds the sweep of the files service (`Files::hold_sweeps`, Task 3) from before the database copy to the last blob, so no blob that the copy names is deleted while the set copies it (an upload is not stopped). The blobs go one at a time in hash order from `blobs.txt`: a blob that the pool has is skipped (spec 10: "a set copies only the blobs that the pool does not have"); else it is read from the files store, its SHA-256 is computed while it streams (64 KiB chunks), it is encrypted for S3, and it goes to the pool through a temp file. A blob that the store does not have, or whose bytes do not have its hash, fails the set (`blob_missing`, `blob_corrupt`, with the first 12 characters of the hash). The hourly trim waits for the hold — the pool is shared, the copy names what to keep — a long backup delays the sweep of the trash.
15. Ruling: the prune (after each set, under the same lock or mutex). Keep the newest `keep` sealed sets of the target (by id); for the target of `backup.target` `keep` is `backup.keep`, for the pre-migration root it is 3. Delete each other set: its `seal` first (so a half-deleted set never counts), then its other files. Delete each set with no seal (a crash leftover; ruling 9) that is not the set of this run. Then the pool: read the `blobs.txt` of each kept set (each checked against its manifest hash, decrypted on S3) as sorted streams, walk the pool in hash order (a local walk of the three directory levels, sorted; an S3 list, which S3 gives in key order), and delete each pool blob that no kept list names. When a kept set cannot be read, is not sorted, or does not check, the prune deletes no pool blob (one `warn` line `backup_prune_skipped`). Memory: one line of each kept list and one page of the list (at most 1 000 keys) — the brief ("prune only what no kept set names — the blob pool is shared") — a list or a walk of a large pool costs one read of each blob name at each set.
16. Ruling: the S3 target. Keys `backup.s3.endpoint`, `backup.s3.region`, `backup.s3.bucket`, `backup.s3.prefix`, `backup.s3.pathStyle`, `backup.s3.accessKeyId`, secret `backup.s3.secretAccessKey`, with the rules and defaults of the `files.s3.*` keys of 1e-5 (spec 9.1; one resolve function for both sections, Task 8). The client is the `S3Blobs` of `ferrobase-s3` with all its rules: no proxy, no redirect, deadlines on the clock, request and download permits, a rate floor, fixed error texts with no URL, query, header or body (fact F22). Two `S3Blobs` share the target: one at the prefix for the files of the sets (named objects, Task 4) and one at `<prefix>/blobs` for the pool. An S3 target needs `FERROBASE_BACKUP_KEY`; a start with `backup.target = s3` and a schedule and no valid key, no secret or a refused bucket stops (the probe of 1e-5: a 4xx stops; a 5xx or a time-out warns, and the scheduled run tries again at its time) — spec 10 and ruling 29; the lessons of 1e-3 to 1e-5 — the backup bucket can be the bucket of the files with another prefix (the README says to keep them apart).
17. Ruling: the secret of the S3 target. In `serve` and in `backup now` it is `Secrets::get(auth, "backup.s3.secretAccessKey")` (env, `.env`, then `_secrets`; it follows `changes()`), through `AuthS3Secret::of(auth, key)` (Task 8 makes the key a field). `ferrobase backup list` and `ferrobase backup restore` read it from the env and `.env` only (`EnvS3Secret`), because a restore runs before any database exists — the rule of `FERROBASE_BACKUP_KEY` — an operator who stored the S3 secret with `config secret set` gives it in the env for a restore (the message names the env name `FERROBASE_BACKUP_S3_SECRET_ACCESS_KEY`).
18. Ruling: the restore (Task 7, Task 11). `ferrobase backup restore <set> --data <dir>`: it takes the data-directory lock (a running server, or a held lock, is refused: `server_running`). A database at `<data>/db/data.sqlite` is refused unless `--replace`. Then: the seal and the manifest (the manifest hash against the seal; on S3 the check value against the key, then the decrypt); each name of the manifest checked by its form (ruling 10; no path comes from a manifest); the database, `blobs.txt` and each part to the staging directory `<data>/restore/<id>/` (0700), each checked by its size and SHA-256; `PRAGMA integrity_check` of the staged database; each blob of `blobs.txt` that `<data>/files` does not have, from the pool, checked by its SHA-256 (the hash is its name) before `LocalBlobs::put` (a content-addressed blob that is added replaces nothing). Only then the staged database gets a new id (`replace_database_id`, spec ruling 30), its `_file_store` row is deleted (the blobs are now local: no row means `local`), its journal mode is `DELETE`, it is checked again and synced. The switch: with `--replace`, `<data>/db` is renamed to `<data>/replaced/<UTC time>/db` and each part file that exists goes to `<data>/replaced/<UTC time>/<place>`; then `<data>/db` is made (0700) and the staged database is renamed to `<data>/db/data.sqlite`, then the parts; the directories are synced; the staging directory goes. The restore never deletes a file of the data directory. A run that stops leaves the staging directory: the next run of the same set checks the staged files again by hash, keeps them, and skips each blob that `<data>/files` has — the brief (crash safety, "checks every hash before it replaces anything", "never deletes live data", "atomic switch", "resume") — a `--replace` keeps the old `db/` in `replaced/`, which the operator removes by hand.
19. Ruling: the master key at a restore. A set holds no master key (ruling 12). After the switch the restore reads the key of the target directory without making one (`FERROBASE_SECRET_KEY` of the env or `.env`, else `<data>/secret.key`; `ferrobase_auth::secrets::key_fits`, Task 7) and compares it with `_meta('auth_key_check')` of the restored copy. It prints one of: the key fits; the database holds no wrapped secret (any key fits); or the warning of 1c section 10: the start needs the master key of the deployment that made the set, and with another key `ferrobase auth reset-secrets --yes` loses each TOTP enrolment and recovery code, each provider secret, each `_secrets` row, and ends each session — spec 10 ("It prints what a restore with another master key loses") — none.
20. Ruling: the scheduled service. `backup.schedule` is a cron text of 3b (`ferrobase_js::CronSpec`, UTC; spec ruling 31); no value means no scheduled set. The service waits on the clock of the database for `next_after(now)`, makes one set of the kind `scheduled`, then computes the next time from the clock after the set. A time that passed while the server was stopped is not made up at the start. One set at a time in the process (a `tokio::sync::Mutex` that is tried, not waited for): a scheduled time that comes during a set is skipped with one `warn` line; `backup now` during a set is refused (`backup_running`). A failed set is one `error` line (`event = "backup_failed"`, `kind`, `code`: a Sentry event with the static call site, fact F29) and the next time tries again. At the stop the service ends first: its cancel flag stops the database copy within one step, the task is aborted and joined, and a set with no seal stays for the next prune — spec 10 and ruling 31 — a set that runs longer than the interval skips the times inside it.
21. Ruling: the control ops. The auth crate gets a hook (`ExtraOps`, Task 10) for the ops of another part, and the binary adds `backup.now` (args `{}`; answer `{set, kind, target, blobsCopied, blobsPresent, bytes, pruned}`) and `backup.list` (answer `{sets: [{id, kind, at, bytes, blobs}]}`). An op of the hook has the authority of the control socket (1c) and goes in the event list of the server log only (no `_auth_events` row: a backup changes no auth state). The answer of `backup.now` waits for the set: the CLI has no time limit on the answer (fact F28) — spec section 2 ("1e gives CLI commands and control-socket ops") — a set holds one of the 8 control connections for its time.
22. Ruling: the commands. `ferrobase backup now --data <dir> [--config] [--env-file] [--public-url] [--app] [--json]` (through the socket when a server runs, else the direct path with the lock and the auth service of the direct path, as `files migrate-store`); `ferrobase backup list --data <dir> [--from target|pre-migration] [--config] [--env-file] [--json]` (it reads the target only and changes nothing; it works while a server runs); `ferrobase backup restore <set> --data <dir> [--from target|pre-migration] [--replace] [--config] [--env-file] [--json]`; `ferrobase backup new-key` (prints `FERROBASE_BACKUP_KEY=<base64url of 32 random bytes>` on stdout and nothing else). Exit 0, 1 (an error, with `{ok: false, error: {code, message}}` on stdout with `--json`), 2 (usage) — spec 10 ("`ferrobase backup now`", "`ferrobase backup restore <set> --data <dir>`") — a public CLI (see "For the owner").
23. Ruling: the keys. `backup.schedule` (a cron text; no default), `backup.target` (`local`, the default, or `s3`), `backup.dir` (an absolute path; default `<data>/backups/local`; it must not be the data directory or below `<data>/db` or `<data>/files`), `backup.keep` (1 to 1 000; default 7), and the `backup.s3.*` keys of ruling 16. Each is a deployment key with no flag; the env names are `FERROBASE_BACKUP_*`. `dev` ignores their env names and `FERROBASE_BACKUP_KEY`. With `backup.target = local`, a set `backup.s3.*` key gives one `warn` line `backup_s3_keys_unused`. A bad value stops the start with the key, its source and the rule, never the value — spec 10 ("`backup.schedule` … `backup.target` (`local` with `backup.dir`, or `s3` with the `backup.s3.*` keys), keeping `backup.keep` sets (default 7)") — the defaults and the env names are public (see "For the owner").
24. Ruling: no secret leaves the backup code. No log line, error, `Debug` text, answer or output holds the backup key, its sub-keys, an S3 secret, a presigned URL, a signature or an answer body. `BackupError` has fixed texts with at most a set id, a part name, a count, an HTTP status and the first 12 characters of a hash. Each log line uses the fields `event`, `kind` and `code` (fact F29) — spec 8.1 and the 1e-4 lessons — none.

## For the owner

These decisions are hard to reverse and the spec does not settle them. Each is decided above; the owner can veto.

1. Ruling 4: the encrypted file format 1 (the header `FBBK`, version, a check value of 16 bytes, a nonce prefix of 19 bytes; chunks of 64 KiB of STREAM BE32; the associated data of the header and the object name) and the HMAC labels `ferrobase/1/backup/encrypt` and `ferrobase/1/backup/check`.
2. Ruling 2: STREAM from the crate `aead-stream` 0.6.0 (fetched; spec section 14 named a feature of `aead` that does not exist).
3. Ruling 10: the members of the manifest beyond the spec's list (`id`, `encrypted`, `keyCheck`, the part sizes, `count`, `blobBytes`) and `schemaVersion = null` for a pre-migration set and a set of the direct path.
4. Rulings 7, 8 and 9: the set id `<YYYYMMDDTHHMMSSZ>-<kind>-<8 hex>`, the target layout (`sets/<id>/…`, `seal`, `blobs.txt`, the pool `blobs/sha256/aa/bb/<hash>`), and pool names that are the SHA-256 of the plain bytes on S3.
5. Rulings 3, 16, 23: the env name `FERROBASE_BACKUP_KEY` (env and `.env` only), the keys `backup.schedule`, `backup.target`, `backup.dir` (default `<data>/backups/local`), `backup.keep`, `backup.s3.*`, and their env names `FERROBASE_BACKUP_*`; the restore reads the S3 secret from the env only (ruling 17).
6. Rulings 21 and 22: the commands `ferrobase backup now|list|restore|new-key` with their flags, and the control ops `backup.now` and `backup.list`.
7. Rulings 11 and 18: a failed pre-migration set stops the start; a restore with `--replace` moves the old `db/` to `<data>/replaced/<time>/` and puts the blobs in the local store (it clears `_file_store`).

## Global Constraints

- Work in `/Users/nas/code/ferrobase-1e6`, branch `services-1e-backups`. Use absolute paths. Never write in `/Users/nas/code/tinycld`, `/Users/nas/code/ferrobase` or another worktree (the scratch manifest of Task 1 is in `$TMPDIR` and is deleted). Start no container: the test S3 server runs in the process of the test.
- Edit files only with the Edit and Write tools (no `sed -i`, no `perl`, no `python`, no shell redirection into a file).
- Each Cargo command has the environment of the project: `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo …`. Do not set `RUSTFLAGS`. A command below that shows `cargo …` alone runs with this environment. Only Task 1 uses the network (one `cargo fetch`, fact F3); each later command works offline.
- **Test first, with the red on an assertion.** Each task writes its failing tests and runs them. The expected failure is an assertion that fails, not only a compile error: when a new name does not exist yet, the task first adds the name with a body that gives a wrong answer (an empty value, an error, `false` or `None`; `todo!()` is not permitted), sees the assertion fail, and then writes the code.
- **Test rules, for each task.** No test sleeps. No test polls with a deadline. No test asserts an upper bound on elapsed time. The one permitted time bound is `HANG_GUARD` (a wait that fails the test after 60 s, on a failure path only; fact F30). A test waits on an event: a channel message, a held step (`Hold::reached` of the test S3 server, a held step of a test hook), a count, an answer, a stderr line, a process exit. Time moves only on a `TestClock` that the test moves (a scheduled time, a deadline of S3). The pacer of a copy in a test counts and does not wait. No random test: no proptest and no random input. A nonce or a set id is random by design: a test checks its form and that two values differ, never a value. The test S3 server binds `127.0.0.1:0`. No test sets an env variable of its own process (`set_var` is `unsafe` in edition 2024): a child process gets its env with `Command::env`, and an in-process key is given as a value. Each task states these rules again in its line "Test rules".
- **Log captures in tests.** A global subscriber leaks between the parallel tests of one binary. A test that reads log lines uses `ferrobase_testlog::capture` (a scoped subscriber of its thread) after `ferrobase_testlog::keep_call_sites_open()`, and asserts only lines with its own marker. A test of a child process reads its stderr through a channel, and its files after the orderly stop.
- **Private directories in tests.** A data directory, a target root or a staging directory of a test is a `tempfile::tempdir()` with mode 0700 set by the test (`std::fs::set_permissions(dir, Permissions::from_mode(0o700))`): the umask of the Linux build machine is 002.
- A check that passes because a step did not run is a failed check. A test that reads a list asserts that it is not empty. A test of "X never happens" has a twin that sees X happen without the fault.
- A failing check is fixed at its root cause. Never get a pass by a second run, a larger time bound, a serial run or a skip. Do not ask if a failure is older than the task.
- No `unwrap()`, no `expect()` and no `#[allow]` on a production path (tests may use them). No `unsafe`: the workspace has `unsafe_code = "forbid"`. Each public item has a doc comment. A lock that can be poisoned is taken with `unwrap_or_else(PoisonError::into_inner)`.
- **SQL text is never built from a variable.** The backup API takes the schema names as the constants of rusqlite (`MAIN_DB`). Each statement of this plan is a static text with bound values (`?1`, …), each pragma a static text.
- **No secret in a log line, an error message, a `Debug` text, an answer or the output** (ruling 24): not the backup key or its sub-keys, not an S3 secret, not a presigned URL, a signature or an S3 answer body. `Debug` of each type that holds key bytes or credentials is hand-written. Sentry gets only the static call site and the allowed fields (fact F29).
- **Bounded work everywhere.** Memory: a stream of 64 KiB chunks (a copy, an encryption, a hash, a download); no file and no list of hashes is held whole in memory (rulings 4, 8, 15). Disk: one database copy and one blob temp file at one time in the work area; `keep` sets in a target; the pool holds only what a kept set names. Concurrency: one set at a time in a process (ruling 20) and on a local target (its `lock`); blobs one at a time; the S3 permits of 1e-5. Time: each S3 request has its clock deadline (fact F22); the database copy has its cancel flag and its busy bound. Blocking work (a SQLite step, a file sync, a hash of a file, `Secrets::get`) runs in `spawn_blocking` on an async path. A start step that writes keeps the data-directory lock: the pre-migration set runs on the writer inside `finish_backend`, never in `spawn_blocking` of the start.
- **The safety rules of the sets.** A set counts only after its seal (ruling 9). A prune deletes only sets that are not kept and pool blobs that no kept list names (ruling 15). A restore checks each hash before it replaces anything, never deletes a file of the data directory, and switches the database last (ruling 18). No path is built from a text of a manifest or of a list that its form check did not pass.
- **Dependencies.** A dependency goes in with the first task whose code (a library, a binary or a test target that the task adds) uses it: an unused dependency fails the deny run (fact F5). A workspace line goes in with its first user.
- **Known-breakable files.** Each task names, in its step "Run", the existing test files that its change can turn red (fact F31).
- No backward compatibility and no upgrade path: the product is not live.
- **The last commands of each task, and each must pass:** `cargo test` for the crates and test targets that the task touched (named in its step "Run"; never the whole workspace); `CARGO_HOME=$HOME/code/vendor/cargo cargo fmt --all --check`; `cargo clippy --workspace --all-targets -- -D warnings`; `cargo clippy --workspace --all-targets --features ferrobase-js/test-support,ferrobase/test-support,ferrobase-auth/test-support,ferrobase-config/test-support,ferrobase-mail/test-support,ferrobase-log/test-support,ferrobase-s3/test-support,ferrobase-backup/test-support -- -D warnings` (from Task 1 on; `ferrobase-backup/test-support` exists from Task 1); `CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --lib --bins -- -D warnings`.
- **Full suites only at the end of the plan** (Task 12), run by the controller on the Linux machine. A task runs its targeted tests.
- Documents, comments, messages and commit messages use ASD-STE100 Simplified Technical English.
- A commit message names no AI tool. One commit for each task at least. Do not push. An implementer dispatches no subagent.
- **Security review.** A task marked **[Security]** is reviewed (on the strongest model) after the task and before the next task starts. The implementer lists in the commit message body each check of the task that stops an attack, a leak or a loss of data, with the test that holds it.
- A task that finds an interface of an earlier task wrong stops and reports. It does not change the interface alone.

## Review Focus

1. **A set that is cut in the middle** (a crash, a stop of the server, a full disk, an S3 service that stalls during a blob or the manifest). No list shows it, no restore takes it, the next prune deletes it and keeps each blob that a kept set names, and the next set completes. [Task 3: W4; Task 6: N3, N4; Task 10: S5]
2. **A restore from a set that is changed, short or of another key** (one byte of the database, of a blob, of `blobs.txt` or of the manifest; a missing blob; an S3 set and another `FERROBASE_BACKUP_KEY`; a manifest with a name like `../../secret.key`). The restore stops before it replaces anything, names the fault, and the data directory is as it was. [Task 7: R2, R3, R4, R5; Task 5: E3]
3. **Writes while a backup runs** (the writer commits between the steps of the copy, the sweep wants to delete a blob that the copy names, an upload of a new blob). The copy is a consistent database that passes `integrity_check`, and each blob it names is in the pool. [Task 2: C2, C3; Task 3: W3]
4. **A prune with a damaged kept set or a shared pool** (a kept `blobs.txt` that does not check, a set with no seal, a pool blob named by an old and a kept set). The prune deletes no blob that a kept set names, and deletes no pool blob at all when a kept list cannot be read. [Task 6: N2, N5, N6]
5. **A secret near an error** (a wrong key, a refused S3 request, a bad `FERROBASE_BACKUP_KEY`, a restore with no S3 secret). No key byte, S3 secret, signature, presigned query or answer body reaches stderr, stdout, a log line, a `Debug` or an error. [Task 1: K4; Task 5: E5; Task 8: G4; Task 11: L6]

## File Map

| Task | Creates | Modifies |
|---|---|---|
| 1 | `crates/ferrobase-backup/{Cargo.toml,src/lib.rs,src/error.rs,src/key.rs,src/sealed.rs,tests/facts_1e6.rs,tests/sealed.rs}` | `Cargo.toml`, `Cargo.lock`, the facts file |
| 2 | `crates/ferrobase-backup/src/copy.rs`, `crates/ferrobase-backup/tests/copy.rs` | `Cargo.toml` (rusqlite `backup`), `crates/ferrobase-backup/{Cargo.toml,src/lib.rs}`, the facts file |
| 3 | `crates/ferrobase-backup/src/{manifest.rs,parts.rs,target.rs,writer.rs}`, `crates/ferrobase-backup/tests/{manifest.rs,local_set.rs}` | `crates/ferrobase-backup/src/lib.rs`, `crates/ferrobase-data/src/files/{rows.rs,service.rs,mod.rs}`, `crates/ferrobase-data/tests/authority.rs` |
| 4 | `crates/ferrobase-s3/tests/named.rs` | `crates/ferrobase-s3/src/{store.rs,config.rs,test_server.rs,lib.rs}`, the facts file |
| 5 | `crates/ferrobase-backup/src/s3_target.rs`, `crates/ferrobase-backup/tests/s3_set.rs` | `crates/ferrobase-backup/{Cargo.toml,src/lib.rs,src/target.rs,src/writer.rs}` |
| 6 | `crates/ferrobase-backup/src/prune.rs`, `crates/ferrobase-backup/tests/prune.rs` | `crates/ferrobase-backup/src/{lib.rs,writer.rs,target.rs,s3_target.rs}` |
| 7 | `crates/ferrobase-backup/src/restore.rs`, `crates/ferrobase-backup/tests/restore.rs`, `crates/ferrobase-auth/tests/key_fits.rs` | `crates/ferrobase-backup/src/lib.rs`, `crates/ferrobase-auth/src/secrets.rs` |
| 8 | `crates/ferrobase/src/backup_settings.rs`, `crates/ferrobase/tests/backup_keys.rs` | `crates/ferrobase-config/src/registry.rs`, `crates/ferrobase-config/tests/layers.rs`, `crates/ferrobase/src/{file_settings.rs,store_service.rs,serve_settings.rs,config_command.rs,lib.rs,main.rs}`, `crates/ferrobase/Cargo.toml`, `crates/ferrobase/tests/{serve_settings.rs,config_cli.rs}` |
| 9 | `crates/ferrobase/tests/backup_pre_migration.rs` | `crates/ferrobase/src/{backend.rs,lib.rs}` |
| 10 | `crates/ferrobase/src/backup_service.rs`, `crates/ferrobase/tests/backup_service.rs`, `crates/ferrobase-auth/tests/control_extra.rs` | `crates/ferrobase-auth/src/{control.rs,service.rs}`, `crates/ferrobase/src/{lib.rs,backend.rs}` |
| 11 | `crates/ferrobase/src/backup_command.rs`, `crates/ferrobase/tests/backup_cli.rs` | `crates/ferrobase/src/{main.rs,lib.rs}` |
| 12 | | `README.md`, `crates/ferrobase/tests/readme.rs`, `docs/specs/2026-12-12-services-1e-design.md`, `docs/specs/2026-11-30-ferrobase-design.md` (no change of `.github/workflows/ci.yml`: its `cargo test --workspace` step runs `ferrobase-backup`, and the dev-dependencies of the crate turn on the test support it needs) |

## Names that the tasks share

| Name | Defined in | Used in |
|---|---|---|
| `ferrobase_backup::{BackupKey, KeyError, BackupError}`, `sealed::{HEADER_LEN, CHUNK, SealWriter, SealReader, seal_file, open_file}` | Task 1 | 3, 5, 6, 7, 8, 10, 11 |
| `ferrobase_backup::copy::{copy_database, DbCopy, Pacer, SystemPacer, CopyHooks, COPY_STEP_PAGES}` | Task 2 | 3, 9, 10, 11 |
| `ferrobase_backup::{Manifest, PartEntry, SetId, Kind, BackupParts, BackupSource, Target, LocalTarget, SetSource, SetReport, write_set}`, `ferrobase_data::files::blob_page_on`, `Files::hold_sweeps` | Task 3 | 5, 6, 7, 9, 10, 11 |
| `ferrobase_s3::{ObjectName, S3Blobs::{put_named, open_named, delete_named, exists_named, list}}`, `test_server` list | Task 4 | 5, 6, 7 |
| `ferrobase_backup::S3Target` | Task 5 | 6, 7, 10, 11 |
| `ferrobase_backup::{prune, PruneReport}` | Task 6 | 9, 10, 11 |
| `ferrobase_backup::{restore, RestoreArgs, RestoreReport}`, `ferrobase_auth::secrets::{key_fits, KeyFit}` | Task 7 | 11 |
| `Registry::allow_env_name`, `ferrobase::backup_settings::{BackupSettings, BackupTargetChoice, backup_key, EnvS3Secret, BACKUP_KEY_ENV}`, `file_settings::s3_keys_of`, `AuthS3Secret::of(auth, key)` | Task 8 | 9, 10, 11 |
| `backend::PreMigration` | Task 9 | 10 |
| `ferrobase_auth::control::ExtraOps`, `Auth::set_extra_ops`, `ferrobase::backup_service::{BackupService, BackupGuard, backup_parts}` | Task 10 | 11 |
| `ferrobase::backup_command::{run, BackupCommand}` | Task 11 | 12 |

---

## Stage A: the backup crate

### Task 1: The facts, the fetch, the backup key and the encrypted format **[Security]**

**Files:**
- Create: `crates/ferrobase-backup/Cargo.toml`, `crates/ferrobase-backup/src/lib.rs`, `crates/ferrobase-backup/src/error.rs`, `crates/ferrobase-backup/src/key.rs`, `crates/ferrobase-backup/src/sealed.rs`, `crates/ferrobase-backup/tests/facts_1e6.rs`, `crates/ferrobase-backup/tests/sealed.rs`
- Modify: `Cargo.toml` (the workspace line `aead-stream`), `Cargo.lock`, `docs/plans/2026-12-14-services-1e-backups-facts.md` (answers B1, B2, B3)

**Interfaces:**
- Consumes: facts F1 to F5.
- Produces:

```rust
// crates/ferrobase-backup/src/key.rs
/// The env name of the backup key (ruling 3).
pub const BACKUP_KEY_ENV: &str = "FERROBASE_BACKUP_KEY";
/// The backup key: 32 bytes, erased on drop. `Debug` prints `BackupKey(..)`.
pub struct BackupKey { /* Zeroizing<[u8; 32]>, the encryption sub-key, the check value */ }
/// Why a text is not a backup key. The text is never part of the message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum KeyError {
    #[error("FERROBASE_BACKUP_KEY is not base64url with no padding")] NotBase64,
    #[error("FERROBASE_BACKUP_KEY must hold 32 bytes")] WrongLength,
}
impl BackupKey {
    /// The key of a text: base64url with no padding of exactly 32 bytes.
    pub fn parse(text: &str) -> Result<BackupKey, KeyError>;
    /// A new random key (for `backup new-key`), and its text.
    pub fn generate() -> Result<(BackupKey, zeroize::Zeroizing<String>), BackupError>;
    /// The check value: the first 16 bytes of HMAC-SHA-256(K, "ferrobase/1/backup/check").
    pub fn check_value(&self) -> [u8; 16];
    /// The check value as 32 lower-case hex characters (the manifest member `keyCheck`).
    pub fn check_hex(&self) -> String;
}

// crates/ferrobase-backup/src/sealed.rs
pub const MAGIC: &[u8; 4] = b"FBBK";
pub const VERSION: u8 = 1;
pub const HEADER_LEN: usize = 40;
pub const CHUNK: usize = 65_536;
pub const TAG_LEN: usize = 16;
/// Encrypts a stream of plain bytes into the format of ruling 4. Holds at most one chunk.
pub struct SealWriter<W: std::io::Write> { /* … */ }
impl<W: std::io::Write> SealWriter<W> {
    /// Writes the header (a new random nonce prefix) to `out`. `name` is the object name of the associated data.
    pub fn new(key: &BackupKey, name: &str, out: W) -> Result<SealWriter<W>, BackupError>;
    /// Adds plain bytes.
    pub fn write_all(&mut self, bytes: &[u8]) -> Result<(), BackupError>;
    /// Writes the last chunk and gives back the output.
    pub fn finish(self) -> Result<W, BackupError>;
}
/// Decrypts the format of ruling 4. Holds at most two encrypted chunks.
pub struct SealReader<R: std::io::Read> { /* … */ }
impl<R: std::io::Read> SealReader<R> {
    /// Reads and checks the header: `BackupError::WrongKey` when the check value is of another key (before any decrypt).
    pub fn new(key: &BackupKey, name: &str, input: R) -> Result<SealReader<R>, BackupError>;
    /// The next plain chunk (at most `CHUNK` bytes), or `None` after the last chunk opened.
    pub fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, BackupError>;
}
/// Encrypts the file `plain` into the new file `sealed` (0600, synced). Gives the SHA-256 and length of the PLAIN bytes.
pub fn seal_file(key: &BackupKey, name: &str, plain: &std::path::Path, sealed: &std::path::Path) -> Result<([u8; 32], u64), BackupError>;
/// Decrypts the file `sealed` into the new file `plain` (0600, synced), at most `max_bytes` plain bytes. Gives the SHA-256
/// and length of the plain bytes.
pub fn open_file(key: &BackupKey, name: &str, sealed: &std::path::Path, plain: &std::path::Path, max_bytes: u64) -> Result<([u8; 32], u64), BackupError>;

// crates/ferrobase-backup/src/error.rs
/// Why a backup step failed. Each text is fixed; it holds at most a set id, a part name, a count, a status and the
/// first 12 characters of a hash (ruling 24).
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BackupError {
    #[error("the backup key is not the key of this set")] WrongKey,
    #[error("an encrypted file is not in the format of a backup")] NotSealed,
    #[error("an encrypted file does not open: it was changed or cut")] Tampered,
    #[error("the file is larger than its limit")] TooLarge,
    #[error("the disk failed: {0:?}")] Io(std::io::ErrorKind),
    #[error("the OS gave no random bytes")] Random,
    // Later tasks add their variants (each with a fixed text).
}
impl BackupError {
    /// The fixed code of the error (`wrong_key`, `not_sealed`, `tampered`, `too_large`, `io`, `random`, …) for an answer
    /// and the field `code` of a log line.
    pub fn code(&self) -> &'static str;
}
```

**Rules:**
- `Cargo.toml` gets, with a comment that names part 1e-6 and ruling 2: `aead-stream = { version = "=0.6.0", features = ["alloc"] }`. `crates/ferrobase-backup/Cargo.toml`: `publish = false`, `[lints] workspace = true`, a feature `test-support = []` (later tasks fill it), dependencies `aead-stream`, `chacha20poly1305`, `hmac`, `sha2`, `subtle`, `zeroize`, `getrandom` (workspace 0.4), `data-encoding`, `thiserror`; dev-dependencies `tempfile`.
- `BackupKey::parse` decodes with `data_encoding::BASE64URL_NOPAD` into a `Zeroizing<Vec<u8>>`, then into `Zeroizing<[u8; 32]>`. The sub-keys are made once in `parse` (HMAC-SHA-256 with the two labels of ruling 3) and kept in `Zeroizing`. `Debug` is hand-written: `BackupKey(..)`.
- `SealWriter::new`: 19 bytes from `getrandom::fill` (an error: `Random`); the header; the associated data = header ‖ `b"ferrobase/1/backup/"` ‖ `name` bytes, built once. It keeps one plain chunk in a `Vec` of capacity `CHUNK + TAG_LEN`: when the chunk is full and more bytes come, it seals it with `encrypt_next_in_place` and writes it; `finish` seals the held bytes (0 to `CHUNK`) with `encrypt_last_in_place`. A counter overflow is `Tampered` (it cannot happen below 256 TiB).
- `SealReader::new` reads exactly 40 bytes (fewer: `NotSealed`), checks the magic and the version (`NotSealed`), compares the check value with `subtle::ConstantTimeEq` (`WrongKey`), and builds the `DecryptorBE32` from the prefix. `next_chunk` reads up to `CHUNK + TAG_LEN` bytes into the held chunk and one more read ahead: a full chunk followed by more bytes opens with `decrypt_next_in_place`; a chunk followed by the end opens with `decrypt_last_in_place`; a chunk shorter than `TAG_LEN`, a failed open, or a read after the last chunk that gives bytes is `Tampered`. An end before any chunk is `Tampered`.
- `seal_file` and `open_file` stream in `CHUNK` pieces, make the output with `OpenOptions::create_new(true)` and mode 0600, `sync_all` it, and hash with `sha2::Sha256`. `open_file` stops with `TooLarge` past `max_bytes` and removes its output on each error.
- The crate logs nothing in this task.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input (a nonce is random by design: the tests check the format and that two nonces differ, never a value); each test has its own 0700 tempdir.

- [ ] **Step 1: The facts.** Answer B1. Make the scratch manifest of B2 in `$TMPDIR/ferrobase-1e6-fetch/` (a `Cargo.toml` with `[package] name = "fetch-1e6"`, `edition = "2024"`, the dependencies of B2, and an empty `src/lib.rs`), run `CARGO_HOME=$HOME/code/vendor/cargo cargo fetch --manifest-path $TMPDIR/ferrobase-1e6-fetch/Cargo.toml` (the network is needed this one time, fact F3; when it is not there, stop and report), read the scratch `Cargo.lock`, answer B2, then delete the scratch directory. Nothing of the worktree changes in this step.

- [ ] **Step 2: Write the failing tests.**
  - `crates/ferrobase-backup/tests/facts_1e6.rs`: **`b3_stream_be32_of_xchacha`** (fact B3: the two ciphertexts, their lengths, the opens in order, and each refusal). Write its first 8 bytes of each ciphertext into B3.
  - `crates/ferrobase-backup/tests/sealed.rs` (helper `key(n)` = `BackupKey::parse` of base64url of 32 bytes `[n; 32]`; `round(len)` = `seal_file` then `open_file` of a file of `len` bytes of the fixed pattern `i % 251`):
    - **K1 `round_trips`:** lengths 0, 1, 65 535, 65 536, 65 537, 131 072 and 200 000: each opens to the same bytes, the hashes of `seal_file` and `open_file` are equal to the SHA-256 of the input, and the sealed length is `40 + chunks × 16 + len` with `chunks = max(1, ceil(len / 65 536))`.
    - **K2 `the_header`:** the first 4 bytes are `FBBK`, byte 4 is 1, bytes 5 to 20 are `check_value()`; two seals of the same file differ in bytes 21 to 39 (the nonce prefix), and both open.
    - **K3 `each_change_is_refused`:** for a sealed file of 131 073 bytes: one changed byte in the header magic (`NotSealed`), in the check value (`WrongKey`), in the nonce prefix (`Tampered`), in the first chunk, in the last chunk (`Tampered`); the file cut by 1 byte, cut at the end of the second chunk (no last chunk) (`Tampered`); one byte added at the end (`Tampered`); the first two chunks swapped (`Tampered`); the name `db.sqlite` sealed and opened as `blobs.txt` (`Tampered`); a header of another key (`WrongKey`). After each refusal the plain output file does not exist.
    - **K4 `the_key_text`:** `parse` of 31 and 33 bytes is `WrongLength`; of text with `=` padding, `+`, or a space is `NotBase64`; the `Display` and the `Debug` of each error and the `Debug` of a key hold no character of the input text (the test input is the marker `mk-k4-` padded to a valid length where possible; assert the marker is absent). `generate()` gives a text that `parse` takes and whose `check_hex()` equals the key's; two calls differ.
    - **K5 `the_limit`:** `open_file(.., max_bytes = 100)` of a sealed file of 101 bytes is `TooLarge`, and no output file is left.

- [ ] **Step 3: Add the crate with wrong bodies** (`parse` gives `Err(NotBase64)` for each text but a fixed one used by no test; `seal_file` writes an empty file; `open_file` gives `Err(Tampered)`), run `cargo test -p ferrobase-backup` — Expected: FAIL on the assertions (B3 passes: it uses only the crates).

- [ ] **Step 4: Implement** by the rules.

- [ ] **Step 5: Run** `cargo test -p ferrobase-backup` — Expected: PASS. Then the last commands of the Global Constraints.

- [ ] **Step 6: Commit** with the security checks in the body (K3: each change, cut, swap, move and wrong key is refused before plain bytes are kept; K2: a fresh nonce prefix for each file; K4: no key text in an error or `Debug`; K5: an open is bounded):

```bash
git add Cargo.toml Cargo.lock crates/ferrobase-backup docs/plans/2026-12-14-services-1e-backups-facts.md
git commit -m "backup: the crate ferrobase-backup with the backup key and the encrypted format"
```

### Task 2: The online copy of the database

**Files:**
- Create: `crates/ferrobase-backup/src/copy.rs`, `crates/ferrobase-backup/tests/copy.rs`
- Modify: `Cargo.toml` (the workspace `rusqlite` line gets `backup`), `crates/ferrobase-backup/Cargo.toml`, `crates/ferrobase-backup/src/lib.rs`, `crates/ferrobase-backup/src/error.rs`, the facts file (answers B4, B5)

**Interfaces:**
- Consumes: Task 1; facts F6 to F10.
- Produces:

```rust
// crates/ferrobase-backup/src/copy.rs
/// The pages of one step (ruling 6).
pub const COPY_STEP_PAGES: i32 = 1_000;
/// The restarts before the rest is one step.
pub const RESTARTS_BEFORE_WHOLE: u32 = 4;
/// The busy or locked steps in a row before the copy fails.
pub const BUSY_TRIES: u32 = 3_000;
/// The wait after a busy step.
pub trait Pacer: Send + Sync { fn busy_wait(&self); }
/// The pacer of production: 10 ms.
#[derive(Debug, Default)] pub struct SystemPacer;
/// Hooks of the tests: called after each step with the step count.
pub trait CopyHooks: Send + Sync { fn after_step(&self, step: u32); }
/// A copy that is checked and closed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbCopy {
    pub path: std::path::PathBuf,
    pub bytes: u64,
    pub sha256: String,          // 64 lower-case hex
    pub database_id: String,     // 16 lower-case hex of _meta('database_id')
    pub steps: u32,
    pub restarts: u32,
}
/// Copies the main database of `source` into the new file `dest` (ruling 6). Blocking: call it on a blocking thread or
/// on the writer.
///
/// # Errors
/// `BackupError::{Cancelled, Busy, Integrity, Sqlite(code), Io(kind)}`. On each error `dest` is removed.
pub fn copy_database(
    source: &rusqlite::Connection,
    dest: &std::path::Path,
    cancel: &std::sync::atomic::AtomicBool,
    pacer: &dyn Pacer,
    hooks: Option<&dyn CopyHooks>,
) -> Result<DbCopy, BackupError>;
/// Opens the database file of a data directory (`<data>/db/data.sqlite`) read-only for a copy (ruling 6).
pub fn open_source(file: &std::path::Path) -> Result<rusqlite::Connection, BackupError>;

// error.rs (new variants)
//   #[error("the copy was stopped")] Cancelled,
//   #[error("the database stayed busy")] Busy,
//   #[error("the copy of the database failed its integrity check")] Integrity,
//   #[error("the database failed: code {0}")] Sqlite(i32),
```

**Rules:**
- The workspace `rusqlite` line gets `"backup"` with a comment that names part 1e-6 (spec section 14). `crates/ferrobase-backup/Cargo.toml` gets `rusqlite`, `ferrobase-data` (path; for `connection`), `sha2` and `data-encoding` (if not there yet); dev-dependencies `ferrobase-data` with `test-support`.
- `open_source`: `ferrobase_data::connection::open_with_flags(file, SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX)`, then `PRAGMA query_only = ON`. A missing file is `Io(NotFound)` (checked with `symlink_metadata` first: SQLite with read-only flags does not make a file, but the message must be clear).
- `copy_database`: `OpenOptions::new().write(true).create_new(true).mode(0o600).open(dest)` then drop (a file that exists is `Io(AlreadyExists)`), `connection::open(dest)`, `Backup::new(source, &mut dest_conn)`; the loop of ruling 6 (`step(COPY_STEP_PAGES)`; `More` → check the cancel flag, call the hook, go on; `Busy` or `Locked` → `pacer.busy_wait()`, count, at `BUSY_TRIES` in a row `Busy`; `Done` → end; a `remaining` larger than the last one counts a restart; at `RESTARTS_BEFORE_WHOLE` the next step is `step(-1)`). A `rusqlite::Error` maps to `Sqlite(extended code)` with no text. After the drop of the `Backup`: `PRAGMA integrity_check(16)` (each row read; anything but one row `ok` is `Integrity`), `SELECT value FROM _meta WHERE key = 'database_id'` (the hex of its bits as `u64`), `PRAGMA journal_mode = DELETE`, the close (`Connection::close`), `sync_all` of the file, then the SHA-256 and the length by a read of 64 KiB chunks. On each error the destination file is removed (also a `-journal` beside it).
- `SystemPacer::busy_wait` is `std::thread::sleep(Duration::from_millis(10))` (production only; the tests give their own pacer).

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; each test has its own 0700 tempdir; a test pacer counts and does not wait; writes between steps come from a `CopyHooks` of the test (deterministic), never from a thread that races.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase-backup/tests/copy.rs` (helper `source_db(dir, rows)` = a file `data.sqlite` made with `connection::open`, `PRAGMA journal_mode = WAL`, `PRAGMA page_size = 1024`, a `_meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL)` with `database_id` = 0x0102030405060708, and tables `a (n INTEGER, pad BLOB)` and `b (n INTEGER, pad BLOB)` where each write adds the same `n` to both in one transaction, with a `pad` of 900 bytes, `rows` times; the writer connection stays open):
  - **Facts B4, B5:** `b4_a_write_between_steps_restarts_the_copy` and `b5_the_copy_needs_no_wal`; answer them.
  - **C1 `a_copy_is_whole_and_checked`:** 3 000 rows (over 3 000 pages): `copy_database(open_source(file), dest, …)` gives `steps > 1`, the copy has 3 000 rows in `a` and in `b`, `database_id` is `0102030405060708`, `sha256` and `bytes` are those of the file, no `dest-wal`, `dest-shm` or `dest-journal` exists, and the mode of `dest` is 0600.
  - **C2 `writes_between_steps_give_a_consistent_copy`:** 3 000 rows; a hook that, after steps 1 and 2, commits one more pair through the writer connection: the copy has `count(a) == count(b)` and `sum(a.n) == sum(b.n)`, passes `integrity_check`, and `restarts >= 1`. The twin: with no hook, `restarts == 0`.
  - **C3 `a_source_that_never_rests_ends_with_one_step`:** a hook that commits a pair after every step: the copy ends (under `HANG_GUARD`), `restarts == RESTARTS_BEFORE_WHOLE`, and the copy is consistent as in C2.
  - **C4 `busy_is_bounded`:** a second connection holds `BEGIN EXCLUSIVE` on a source in rollback mode (`journal_mode = DELETE`) before the copy: the copy gives `Err(Busy)` after exactly `BUSY_TRIES` calls of the counting pacer, and `dest` does not exist. The twin: the exclusive transaction ends inside the pacer at its 5th call (the pacer commits it): the copy ends `Ok`.
  - **C5 `a_cancel_stops_the_copy`:** a hook that sets the cancel flag after step 1: `Err(Cancelled)`, and `dest` does not exist.
  - **C6 `a_damaged_copy_is_refused`:** the integrity check is driven by a source whose file had one page of an index zeroed by hand (`PRAGMA writable_schema` is not used: the test writes zero bytes at the offset of the root page of an index read from `sqlite_schema`, with the writer closed): `Err(Integrity)`, and `dest` does not exist. The twin: the same source before the damage copies `Ok`.
  - **C7 `the_destination_must_be_new`:** a `dest` that exists is `Err(Io(AlreadyExists))`, and its bytes are unchanged.

- [ ] **Step 2: Add the names with wrong bodies** (`copy_database` gives `Err(Busy)`), run `cargo test -p ferrobase-backup --test copy` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase-backup`, `cargo test -p ferrobase-data --features test-support --test authority`, `cargo test -p ferrobase --features test-support --test data_new_id` (the `backup` feature changes the build of `rusqlite` for each crate) — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit:**

```bash
git add Cargo.toml Cargo.lock crates/ferrobase-backup docs/plans/2026-12-14-services-1e-backups-facts.md
git commit -m "backup: the online copy of the database with steps, restarts and an integrity check"
```

### Task 3: The manifest, the parts, the local target and the set writer **[Security]**

**Files:**
- Create: `crates/ferrobase-backup/src/manifest.rs`, `crates/ferrobase-backup/src/parts.rs`, `crates/ferrobase-backup/src/target.rs`, `crates/ferrobase-backup/src/writer.rs`, `crates/ferrobase-backup/tests/manifest.rs`, `crates/ferrobase-backup/tests/local_set.rs`
- Modify: `crates/ferrobase-backup/{Cargo.toml,src/lib.rs,src/error.rs}`, `crates/ferrobase-data/src/files/rows.rs` (`blob_page_on`), `crates/ferrobase-data/src/files/service.rs` (`hold_sweeps`), `crates/ferrobase-data/src/files/mod.rs`, `crates/ferrobase-data/tests/authority.rs` (an `ENTRIES` row for `files::rows::blob_page_on` if the scan lists it)

**Interfaces:**
- Consumes: Tasks 1 and 2; facts F24, F25.
- Produces:

```rust
// crates/ferrobase-data/src/files/rows.rs
/// The query of `FilesOp::BlobPage` on a connection of the caller (a copy of the database, ruling 12 of 1e-6).
pub fn blob_page_on(conn: &rusqlite::Connection, after: Option<&str>, limit: usize) -> rusqlite::Result<Vec<String>>;
// crates/ferrobase-data/src/files/service.rs
impl Files {
    /// Holds the sweep: no blob of the trash is deleted while the guard lives (1e-6 ruling 14).
    pub async fn hold_sweeps(&self) -> tokio::sync::MutexGuard<'_, ()>;
}

// crates/ferrobase-backup/src/manifest.rs
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind { PreMigration, Scheduled, Manual }            // text: pre-migration, scheduled, manual
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SetId(String);
impl SetId {
    /// A new id at `at_ms` (ruling 7).
    pub fn new(at_ms: i64, kind: Kind) -> Result<SetId, BackupError>;
    /// The id of a text that has the form of ruling 7; `None` else.
    pub fn parse(text: &str) -> Option<SetId>;
    pub fn as_str(&self) -> &str;
    pub fn kind(&self) -> Kind;
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartEntry { pub name: String, pub bytes: u64, pub sha256: String, pub count: Option<u64> }
/// The manifest, format 1 (ruling 10).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub id: SetId, pub kind: Kind, pub at: i64, pub binary: String, pub schema_version: Option<String>,
    pub database_id: String, pub encrypted: bool, pub key_check: Option<String>, pub parts: Vec<PartEntry>, pub blob_bytes: u64,
}
impl Manifest {
    /// The JSON bytes, members in the order of ruling 10.
    pub fn to_bytes(&self) -> Vec<u8>;
    /// The manifest of bytes, with each check of ruling 10 (at most 64 KiB).
    pub fn parse(bytes: &[u8]) -> Result<Manifest, BackupError>;
    /// The entry of a part name.
    pub fn part(&self, name: &str) -> Option<&PartEntry>;
}
/// The text of a seal for the stored bytes of a manifest.
pub fn seal_text(manifest_bytes: &[u8]) -> String;
/// Whether a part name has a permitted form: `db.sqlite`, `blobs.txt`, or `parts/<name>` (ruling 12).
pub fn part_name_is_valid(name: &str) -> bool;

// crates/ferrobase-backup/src/parts.rs
/// A part that keeps data out of the main database (ruling 13).
pub trait BackupSource: Send + Sync {
    /// The place of the part's file in the data directory (relative).
    fn place(&self) -> &std::path::Path;
    /// Writes one consistent file of the part's data into `out`.
    fn snapshot(&self, out: &mut std::fs::File) -> std::io::Result<()>;
}
/// The registered parts, in name order.
#[derive(Default, Clone)]
pub struct BackupParts { /* BTreeMap<String, Arc<dyn BackupSource>> */ }
impl BackupParts {
    /// Registers a part. Refuses a name or a place that ruling 12 refuses, and a name given two times.
    pub fn register(&mut self, name: &str, source: std::sync::Arc<dyn BackupSource>) -> Result<(), BackupError>;
    pub fn iter(&self) -> impl Iterator<Item = (&str, &std::sync::Arc<dyn BackupSource>)>;
    pub fn is_empty(&self) -> bool;
}

// crates/ferrobase-backup/src/target.rs
/// A place of sets (ruling 8). Names are relative to the root and passed their form check.
pub trait Target: Send + Sync + std::fmt::Debug {
    /// `local <dir>` or `s3 <endpoint> <bucket> <prefix>`, for messages and answers.
    fn describe(&self) -> String;
    /// Whether the files of the target are encrypted.
    fn encrypted(&self) -> bool;
    /// Stores the local file `from` (plain) as the set file `name` of `set`; it is encrypted on an encrypted target.
    fn put_set_file<'a>(&'a self, set: &'a SetId, name: &'a str, from: &'a std::path::Path) -> TargetFuture<'a, ()>;
    /// Stores the text of a seal (never encrypted).
    fn put_seal<'a>(&'a self, set: &'a SetId, text: &'a str) -> TargetFuture<'a, ()>;
    /// Reads the set file `name` of `set` into the new local file `to` (plain), at most `max_bytes`; gives the SHA-256
    /// (hex) and length of the plain bytes.
    fn get_set_file<'a>(&'a self, set: &'a SetId, name: &'a str, to: &'a std::path::Path, max_bytes: u64) -> TargetFuture<'a, (String, u64)>;
    /// The text of the seal of `set`, or `None`.
    fn get_seal<'a>(&'a self, set: &'a SetId) -> TargetFuture<'a, Option<String>>;
    /// The stored (as stored: encrypted on S3) bytes of the manifest of `set`, at most 64 KiB + overhead.
    fn get_manifest_stored<'a>(&'a self, set: &'a SetId) -> TargetFuture<'a, Vec<u8>>;
    /// Each set id of the target, sealed or not, in id order, with whether it has a seal.
    fn sets<'a>(&'a self) -> TargetFuture<'a, Vec<(SetId, bool)>>;
    /// Deletes the seal of `set`, then each of its other files.
    fn delete_set<'a>(&'a self, set: &'a SetId) -> TargetFuture<'a, ()>;
    /// Whether the pool has `hash`.
    fn pool_has<'a>(&'a self, hash: &'a str) -> TargetFuture<'a, bool>;
    /// Stores the local plain file `from` as the pool blob `hash` (the caller checked its hash).
    fn pool_put<'a>(&'a self, hash: &'a str, from: &'a std::path::Path) -> TargetFuture<'a, ()>;
    /// Reads the pool blob `hash` into the new local file `to` (plain); gives the SHA-256 (hex) and length.
    fn pool_get<'a>(&'a self, hash: &'a str, to: &'a std::path::Path, max_bytes: u64) -> TargetFuture<'a, (String, u64)>;
    /// The pool hashes after `after`, in order, at most 1 000.
    fn pool_page<'a>(&'a self, after: Option<&'a str>) -> TargetFuture<'a, Vec<String>>;
    /// Deletes the pool blob `hash`.
    fn pool_delete<'a>(&'a self, hash: &'a str) -> TargetFuture<'a, ()>;
    /// A local directory of this target for work files (private; emptied at each open).
    fn work_dir(&self) -> &std::path::Path;
}
pub type TargetFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = Result<T, BackupError>> + Send + 'a>>;
/// The local target (rulings 5, 8). Its methods also have blocking forms for the pre-migration set (ruling 11).
#[derive(Debug)]
pub struct LocalTarget { /* root, LocalBlobs of root/blobs, the lock file */ }
impl LocalTarget {
    /// Opens (and makes, 0700) the root; refuses a root that another user owns or that the group or others can write
    /// (`BackupError::UnsafeTarget`), and a root whose `lock` another process holds (`BackupError::Running`). The lock is
    /// held while the value lives. Empties `tmp/` and `work/`.
    pub fn open(root: &std::path::Path) -> Result<LocalTarget, BackupError>;
    /// The blocking form of a database-only set (pre-migration, ruling 11): copy from `source`, then manifest and seal.
    pub fn write_db_only_set_blocking(&self, source: &rusqlite::Connection, at_ms: i64, kind: Kind, binary: &str, cancel: &std::sync::atomic::AtomicBool, pacer: &dyn crate::copy::Pacer) -> Result<SetReport, BackupError>;
}

// crates/ferrobase-backup/src/writer.rs
/// What a set copies besides the database (ruling 14).
pub struct SetSource<'a> {
    /// The connection of the copy (its own, from `copy::open_source`, ruling 6). Owned: the copy moves it to a blocking
    /// thread.
    pub database: rusqlite::Connection,
    /// The files service: its store gives the blobs; `None` for a database-only set.
    pub files: Option<&'a ferrobase_data::files::Files>,
    pub parts: &'a BackupParts,
    pub kind: Kind,
    pub at_ms: i64,
    pub binary: &'a str,
    pub schema_version: Option<&'a str>,
    pub key_check: Option<String>,
}
/// What a set did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetReport { pub set: SetId, pub bytes: u64, pub blobs: u64, pub blobs_copied: u64, pub blobs_present: u64 }
/// Makes one set on `target` (ruling 9). The database copy runs on a blocking thread.
pub async fn write_set(target: &dyn Target, source: SetSource<'_>, cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>) -> Result<SetReport, BackupError>;

// error.rs (new variants): UnsafeTarget, Running, BadManifest, BadName, BlobMissing { hash12: String },
// BlobCorrupt { hash12: String }, PartFailed { name: String }, Store(std::io::ErrorKind).
```

**Rules:**
- `blob_page_on` is the text of `blob_page` (fact F25), moved out of it (`blob_page` calls it); a hash `after` is checked by `check_hash` first.
- `hold_sweeps` locks `sweep_lock` (fact F25).
- `SetId::new`: the UTC fields from `at_ms` with the civil-date arithmetic of days (no new crate: the same algorithm as `civil_from_days` of `ferrobase-js`, copied with its source named in a comment), 4 bytes of `getrandom`. `SetId` refuses each text that is not of the form of ruling 7.
- `Manifest::parse`: `serde_json::from_slice` into a struct with `#[serde(deny_unknown_fields, rename_all = "camelCase")]`, then: `format == 1`, `SetId::parse(id)` and its kind equal to `kind`, 16 hex for `databaseId`, `keyCheck` 32 hex or null and null exactly when `encrypted` is false, `parts` 1 to 64 entries with each name by `part_name_is_valid` and no repeat, `db.sqlite` and `blobs.txt` present, each `sha256` 64 lower-case hex, `count` present only for `blobs.txt`. Each fault is `BadManifest` (no text of the input).
- `part_name_is_valid`: `db.sqlite`, `blobs.txt`, or `parts/` followed by `^[a-z][a-z0-9_-]{0,31}$`.
- `BackupParts::register`: the name of ruling 12; the place is relative, each segment `^[A-Za-z0-9._-]+$` and not `.` or `..`, not below `db` or `files`, and not one of `lock`, `secret.key`, `secret.key.new`, `secret.key.to-env`, `ferrobase.toml`, `captured-mail.jsonl`, `.env`; else `BadName`.
- `LocalTarget`: the root is made with mode 0700 (`DirBuilder::mode`); its metadata (owner = the effective uid, no group or other write bit; a link is refused) is checked after the make; `lock` is opened with `create(true)` and `try_lock` (held: `Running`). `sets/`, `blobs/` (a `LocalBlobs::at`), `work/` (emptied at open). A set file is written to `work/`, synced, then renamed to `sets/<id>/<name>` (the directory `parts/` made when needed) and the directory synced. `put_seal` writes `seal` the same way. `sets()` reads `sets/` and keeps each entry whose name `SetId::parse` takes (other names are skipped with one `warn` line `backup_stray_name` and never deleted). `delete_set` removes `seal` first and syncs the directory, then the other files and the directory. `pool_page` walks `blobs/sha256/<2>/<2>/<64>` in sorted order and gives each name that is a hash and whose path matches it. The blocking forms are the same code; the async trait methods call them in `spawn_blocking`.
- `write_set`: (1) `SetId::new`; (2) the database copy (`copy_database` in `spawn_blocking`, with the owned source connection moved in and dropped there, the cancel flag `Arc` cloned in, and the destination in `work_dir()`); (3) `blob_page_on` pages of the COPY (opened read-only) written to `work/blobs.txt`, one hash a line, while each page is in order after the last; (4) when `files` is given: under `files.hold_sweeps()` taken BEFORE step 2, for each line of `blobs.txt`: `pool_has` → `blobs_present += 1`; else `files.store().open(hash, None)` (`NotFound` → `BlobMissing`), the chunks go to a temp file of `work_dir()` with SHA-256 (another hash: `BlobCorrupt`), `pool_put`, `blobs_copied += 1`; the size of each blob adds to `blob_bytes`; the temp file goes after each blob; (5) each part: `snapshot` into a work file (an error: `PartFailed { name }`), its hash; (6) `put_set_file` of `db.sqlite`, `blobs.txt`, each part; (7) the manifest (`encrypted = target.encrypted()`, `key_check` from the source), `put_set_file("manifest.json")`; (8) the seal from the STORED bytes of the manifest (`get_manifest_stored`); (9) the work files go. Each error removes the work files and returns; the set stays unsealed.
- `LocalTarget::write_db_only_set_blocking` is steps 1, 2, 6 (no blob, an empty `blobs.txt` with `count` 0), 7, 8 for the pre-migration set, all blocking.
- Log lines: `info` `event = "backup_set_done"` with `kind`, the counts and `bytes`; nothing else.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input (a set id has a random part: the tests check its form, never its value); each root is a 0700 tempdir; the files service is the one of `files_scene`-like helpers of `ferrobase-data` tests (a `Database` with the format-6 empty schema and `Durability::Off`, `Files::open` at `<dir>/files`), with the `HeldStore` pattern of `crates/ferrobase-data/tests/blob_store.rs` copied into the test (a store that counts calls and can hold its next `open`).

- [ ] **Step 1: Write the failing tests.**
  - `crates/ferrobase-backup/tests/manifest.rs`: **M1 `a_manifest_round_trips`** (all members; the member order of the JSON text is the order of ruling 10). **M2 `each_fault_is_refused`:** a table of manifests changed by one member each: `format` 2, an unknown member, a missing `parts`, `id` `../x`, `id` of another kind than `kind`, `databaseId` of 15 hex, `keyCheck` set with `encrypted` false, a part `parts/../../secret.key`, `parts/Up`, `/etc/passwd`, a repeat part, 65 parts, a `sha256` with upper case, no `db.sqlite` → each `BadManifest`. **M3 `set_ids`:** `SetId::new(1_765_681_200_000, Scheduled)` starts with `20251214T030000Z-scheduled-` and has 8 hex after; two ids of one time differ; `parse` takes them; `parse` of `20251214T030000Z-other-00000000`, `x`, and an id with `/` is `None`. **M4 `part_registration`:** `register("yjs", place "yjs/store.bin")` passes; names `Yjs`, `a/b`, `x` × 33, and places `../x`, `/abs`, `db/x`, `files/x`, `secret.key`, `.env`, `ferrobase.toml`, `lock` are `BadName`; a second `yjs` is refused.
  - `crates/ferrobase-backup/tests/local_set.rs` (helpers: a 0700 data dir with a `Database` and `Files`, two uploads with distinct bytes and one with the bytes of the first, a probe part that writes `probe-bytes`; `LocalTarget::open(<dir>/target)`):
    - **W1 `a_set_holds_the_database_the_blobs_and_the_parts`:** `write_set` gives `blobs == 2`, `blobs_copied == 2`, `blobs_present == 0`; the target has `sets/<id>/{db.sqlite,blobs.txt,parts/probe,manifest.json,seal}`; `blobs.txt` holds the two hashes in order; each pool blob has its bytes; the manifest parses, `encrypted` false, `keyCheck` null, its part hashes are the SHA-256 of the files; the seal is `seal_text` of the stored manifest; the copy opens and has the two `_files` rows; every file mode is 0600 and every directory 0700.
    - **W2 `only_new_blobs_are_copied`:** a second `write_set` after one more upload: `blobs == 3`, `blobs_copied == 1`, `blobs_present == 2`, and the `HeldStore` saw exactly one `open`.
    - **W3 `the_sweep_waits_for_the_set`:** `held.hold_next_open()` holds the first blob read of the set (it comes after the copy, so the copy names both blobs). While the hold is reached, the test deletes the second file unattached (its hash goes to the trash) and starts `files.sweep()` in a task. The test releases the hold. The set ends `Ok` with `blobs == 2`, and the pool has both blobs. Then the sweep task ends (under `HANG_GUARD`), and the files store no longer has the deleted blob. The twin: with no set, the same delete and sweep remove the blob, and the sweep ends with no release.
    - **W4 `a_failure_leaves_no_seal`:** the store gives `NotFound` for the second blob (`HeldStore` fault): `Err(BlobMissing { hash12 })` with the first 12 characters of that hash; `sets()` lists the set with `false` (no seal); `work/` is empty. A changed blob on the local files store (same path, other bytes): `Err(BlobCorrupt { .. })`, no seal.
    - **W5 `a_set_holds_nothing_else`:** a data directory with `secret.key`, `.env`, `ferrobase.toml`, `captured-mail.jsonl`, `db/logs.sqlite` and `build/x`: after `write_set`, the list of every file below the target (a recursive walk) is exactly the files of W1 and the pool, and no file content of the target holds the marker bytes `mk-w5-secret` that the test wrote in `secret.key` and `.env`.
    - **W6 `the_root_rules`:** a root with mode 0770 is `Err(UnsafeTarget)`; a second `LocalTarget::open` of a held root is `Err(Running)`; after the first drops, it opens.
    - **W7 `a_db_only_set`:** `write_db_only_set_blocking` on a source connection: a sealed set with `blobs.txt` empty and `count` 0, and no pool blob.

- [ ] **Step 2: Add the names with wrong bodies** (`write_set` gives `Err(Io(Other))`; `Manifest::parse` gives `Err(BadManifest)`; `SetId::parse` gives `None`; `register` refuses each name), run `cargo test -p ferrobase-backup --features test-support --test manifest --test local_set` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase-backup --features test-support`, `cargo test -p ferrobase-data --features test-support --test authority --test file_service --test blob_store --test file_migrate`, `cargo test -p ferrobase-data --lib files` — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit** with the security checks in the body (W5: a set holds only the database, the named blobs and the registered parts; M2, M4: no path from a manifest or a part name leaves its place; W4: a failed set has no seal; W3: no blob that the copy names is swept during the set; W6: a target that others can write is refused):

```bash
git add crates/ferrobase-backup crates/ferrobase-data
git commit -m "backup: the manifest, the parts, the local target and the set writer"
```

### Task 4: Named objects and a list in the S3 store **[Security]**

**Files:**
- Create: `crates/ferrobase-s3/tests/named.rs`
- Modify: `crates/ferrobase-s3/src/store.rs`, `crates/ferrobase-s3/src/config.rs`, `crates/ferrobase-s3/src/test_server.rs`, `crates/ferrobase-s3/src/lib.rs`, the facts file (answer B6)

**Interfaces:**
- Consumes: facts F22, F23.
- Produces:

```rust
// crates/ferrobase-s3/src/config.rs
/// A checked object name below the prefix: 1 to 512 bytes, segments of `[A-Za-z0-9._-]` (not `.` or `..`) joined by `/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectName(String);
impl ObjectName {
    pub fn new(name: &str) -> Option<ObjectName>;
    pub fn as_str(&self) -> &str;
}
impl S3Config {
    /// The object key of a name: `<prefix>/<name>` (or `<name>` with no prefix).
    pub fn named_key(&self, name: &ObjectName) -> String;
}

// crates/ferrobase-s3/src/store.rs
impl S3Blobs {
    /// PUT of the temp file as the object `name` (multipart over `PART_BYTES`, as `put`).
    pub async fn put_named(&self, name: &ObjectName, temp: ferrobase_data::files::TempBlob) -> Result<(), S3Error>;
    /// GET of the object `name` (the deadlines, the idle limit and the rate floor of `open`). Missing: `S3Error::NotFound`.
    pub async fn open_named(&self, name: &ObjectName) -> Result<ferrobase_data::files::BlobStream, S3Error>;
    /// HEAD of the object `name`.
    pub async fn exists_named(&self, name: &ObjectName) -> Result<bool, S3Error>;
    /// DELETE of the object `name` (2xx and 404 are done).
    pub async fn delete_named(&self, name: &ObjectName) -> Result<(), S3Error>;
    /// One page of ListObjectsV2 below `under` (a name that ends with `/`, or empty), after `start_after` (a name below
    /// it), at most `max` (1 to 1 000) keys: the names relative to the prefix and their sizes, in key order, and whether
    /// more keys follow.
    pub async fn list(&self, under: &str, start_after: Option<&str>, max: usize) -> Result<(Vec<(ObjectName, u64)>, bool), S3Error>;
}
// test_server.rs: GET of the bucket with `list-type=2` answers ListObjectsV2 (prefix, start-after, max-keys,
// continuation-token), path style, keys in byte order, `IsTruncated` and `NextContinuationToken`.
// `S3Server::fail_next("LIST", …)` fails the next list.
```

**Rules:**
- `ObjectName::new` refuses an empty name, more than 512 bytes, an empty segment, `.`, `..`, and each byte outside the set; `named_key` joins with the one `/` of the prefix rule of 1e-5.
- `put_named`, `open_named`, `exists_named`, `delete_named` share the code of `put`, `open`, `exists`, `delete` (the key comes from `named_key` instead of `key_of`); every rule of 1e-5 holds: the permits, the clock deadlines, the backstop, the idle limit and rate floor of a download, the fixed errors, the drain of a refusal, the abort of a failed multipart upload.
- `list`: `ListObjectsV2` with `with_prefix(<prefix>/<under>)`, `with_start_after(<prefix>/<start_after>)` when given, `with_max_keys(max)`; one request through `exchange` with `HEADERS_LIMIT`; the body is read with `read_text` with a limit of `LIST_BYTES` = 1 MiB (1 000 keys of 512 bytes) inside the same deadline; `parse_response` (an error: `BadAnswer`); each key must start with the prefix and its rest must pass `ObjectName::new` (else `BadAnswer`: a service that gives a key out of the prefix is refused); a `size` that is missing is `BadAnswer`. `more` is `is_truncated` of the answer (read as the presence of `next_continuation_token`: the plan pages with `start_after`, which needs no token). No key, token or body text is logged.
- The test server: `GET /<bucket>?list-type=2&…` reads the four parameters, lists the stored keys in byte order with the prefix, after `start-after`, at most `max-keys` (default 1 000), and writes the XML of S3 (`ListBucketResult`, `Name`, `Prefix`, `KeyCount`, `MaxKeys`, `IsTruncated`, each `Contents` with `Key`, `Size`, `ETag`, `LastModified`, and `NextContinuationToken` when truncated). The signature is checked as for each request. `Seen.method` is `LIST` for such a request (so `count("LIST")` and `fail_next("LIST", …)` work).

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; the test S3 server on `127.0.0.1:0` with a `TestClock`; each temp file in a 0700 tempdir.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase-s3/tests/named.rs`:
  - **Fact B6** `b6_the_list_answer_parses` (the XML of the test server for keys with a space and `%`); answer B6.
  - **O1 `named_objects`:** with prefix `bk`: `put_named("sets/a/db.sqlite", temp of 3 bytes)` stores the key `bk/sets/a/db.sqlite`; `open_named` reads the 3 bytes; `exists_named` true; `delete_named` then `exists_named` false; `open_named` of a missing name is `NotFound`; a body of 17 MiB is a multipart upload (`multipart()` of the server shows one upload of 2 parts).
  - **O2 `names_are_checked`:** `ObjectName::new` of `../x`, `a//b`, `a/./b`, `/a`, `a/`, `a b`, `a%2f` and 513 bytes is `None`; `sets/20261214T030000Z-manual-0a0b0c0d/seal` passes.
  - **O3 `a_list_in_pages`:** 5 objects below `bk/sets/` and 2 below `bk/blobs/`: `list("sets/", None, 2)` gives 2 names relative to the prefix and `more`; then with `start_after` = the last name, 2 more and `more`; then 1 and not `more`; the five names are in byte order and none is below `blobs/`.
  - **O4 `a_list_out_of_the_prefix_is_refused`:** the server is told (a test switch `answer_list_with_key("other/x")`) to put a key without the prefix in the answer: `Err(BadAnswer)`.
  - **O5 `the_deadlines_hold`:** a held `LIST` (`hold("LIST")`) and the clock moved past `HEADERS_LIMIT` (30 s): `Err(Timeout)`. A held `PUT` of `put_named` past `PUT_LIMIT` (120 s): `Err(Timeout)`, and no object exists after the hold is released and the request ends.
  - **O6 `no_secret_in_errors`:** `fail_next("LIST", 403, 1, "mk-o6")` then `list`: the error is `Status(403)`; its `Display` and `Debug` hold no `mk-o6`, no `X-Amz-` and not the secret; a captured log of the call (`ferrobase_testlog::capture`) holds none of them.

- [ ] **Step 2: Add the names with wrong bodies** (`ObjectName::new` gives `None`; `list` gives an empty page), run `cargo test -p ferrobase-s3 --features test-support --test named` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase-s3 --features test-support` (all its tests: `store.rs`, `test_server.rs`, `sweep.rs`, `client.rs` are known-breakable), `cargo test -p ferrobase --features test-support --test files_s3_serve --test files_migrate_cli` — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit** with the security checks in the body (O2: a name cannot leave the prefix; O4: a list answer out of the prefix is refused; O5: each new request has its clock deadline; O6: no secret, query or body in an error or a log line):

```bash
git add crates/ferrobase-s3 docs/plans/2026-12-14-services-1e-backups-facts.md
git commit -m "s3: named objects and a paged list, with the rules of the store"
```

### Task 5: The S3 target, encrypted **[Security]**

**Files:**
- Create: `crates/ferrobase-backup/src/s3_target.rs`, `crates/ferrobase-backup/tests/s3_set.rs`
- Modify: `crates/ferrobase-backup/Cargo.toml` (`ferrobase-s3`; dev and `test-support`: `ferrobase-s3/test-support`), `crates/ferrobase-backup/src/{lib.rs,error.rs,target.rs,writer.rs}`

**Interfaces:**
- Consumes: Tasks 1, 3 and 4; fact F22.
- Produces:

```rust
// crates/ferrobase-backup/src/s3_target.rs
/// The S3 target (ruling 16): the sets at the prefix, the pool at `<prefix>/blobs`, each file encrypted (ruling 4).
pub struct S3Target { /* objects: S3Blobs, pool: S3Blobs, key: Arc<BackupKey>, work: LocalBlobs, describe text */ }
impl std::fmt::Debug for S3Target { /* the describe text only */ }
impl S3Target {
    /// The target. `config` is the configuration of `backup.s3.*` (its prefix is the root); `work` is a private local
    /// directory of temp files (made 0700, emptied).
    pub fn new(
        config: ferrobase_s3::S3Config,
        secret: std::sync::Arc<dyn ferrobase_s3::S3Secret>,
        clock: std::sync::Arc<dyn ferrobase_data::Clock>,
        key: std::sync::Arc<BackupKey>,
        work: &std::path::Path,
    ) -> Result<S3Target, BackupError>;
    /// One HEAD of the bucket (the probe of 1e-5).
    pub async fn probe(&self) -> Result<(), BackupError>;
}
impl Target for S3Target { /* … */ }
// error.rs: `BackupError::S3 { code: &'static str, status: Option<u16> }` (the code of `S3Error`, fixed) — no text of S3.
```

**Rules:**
- The pool store is an `S3Blobs` with the same configuration and the prefix `<prefix>/blobs` (`blobs` when the prefix is empty): its keys are `<prefix>/blobs/sha256/aa/bb/<hash>` (ruling 8). The objects store has the prefix of the configuration. Both have the default `S3Limits`.
- `put_set_file(set, name, from)`: `seal_file(key, "<set>/<name>", from, temp)` into a temp of `work`, then `put_named("sets/<set>/<name>")`. `pool_put(hash, from)`: `seal_file(key, "blob/<hash>", …)` then `BlobStore::put(hash, temp)` of the pool store. `get_set_file` and `pool_get`: `open_named`/`open` streamed into a temp file of `work` (at most `max_bytes + overhead` bytes: the stream stops with `TooLarge` past it), then `open_file(key, <the same name>, temp, to, max_bytes)`; the temp goes. `put_seal`: a plain temp file and `put_named("sets/<set>/seal")`. `get_seal`: `open_named` read to at most 128 bytes; `NotFound` → `None`. `get_manifest_stored`: the raw bytes of `sets/<set>/manifest.json`, at most 64 KiB + 40 + 16 bytes. `sets()`: `list("sets/", …)` in pages; each name `sets/<id>/<file>` whose `<id>` passes `SetId::parse` adds the id; `seal` sets its flag; other names are skipped with one `warn` line `backup_stray_name` (no name in it). `delete_set`: `delete_named` of the seal first, then of each name that a list below `sets/<id>/` gives. `pool_page(after)`: the pool store's `list("sha256/", start_after = sha256/<a>/<b>/<after>, 1000)`; each name `sha256/<2>/<2>/<64 hex>` whose parts agree gives its hash; another name is skipped (warn, no name). `pool_has` = `exists` of the pool store; `pool_delete` = `delete`.
- `encrypted()` is true; `describe()` is `s3 <endpoint> <bucket> <prefix>` (the identity text of 1e-5, never the key id).
- Each `S3Error` maps to `BackupError::S3 { code, status }` with the fixed code (`timeout`, `connect`, `status`, `no_credentials`, `not_found`, `bad_answer`, `busy`, `client`, `body`).
- `write_set` sets `key_check` of the manifest from the target (Task 3 gave it as a field of `SetSource`: the binary fills it from the key; for an encrypted target with no `key_check` the writer refuses with `BackupError::NoKey` before any request).

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; the test S3 server on `127.0.0.1:0` with a `TestClock`; each local directory a 0700 tempdir; the data directory and `Files` of Task 3's helpers.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase-backup/tests/s3_set.rs`:
  - **E1 `an_s3_set_is_encrypted`:** `write_set` to an `S3Target` (prefix `bk`) of the data of W1: the server has `bk/sets/<id>/{db.sqlite,blobs.txt,parts/probe,manifest.json,seal}` and `bk/blobs/sha256/aa/bb/<hash>` for each blob; each object but `seal` starts with `FBBK` and holds none of the plain bytes (the test checks that the 64-byte marker `mk-e1` of the first upload and the text `"format"` are absent from every object); the manifest decrypts (with `open_file` and the name `<id>/manifest.json`) to a manifest with `encrypted` true and `keyCheck` = `check_hex()`.
  - **E2 `only_new_blobs_go_up`:** a second set after one more upload: `blobs_copied == 1`, `blobs_present == 2`, and the server's `count("PUT")` grew by 1 + the set files (5).
  - **E3 `another_key_does_not_open`:** `get_set_file` of `db.sqlite` with a target of another key: `Err(WrongKey)`, before any decrypt (the plain output file does not exist). An object of another set moved to this set's name (the test copies the server's bytes of `sets/A/db.sqlite` to `sets/B/db.sqlite`): `Err(Tampered)`. A pool blob moved to another hash's key: `Err(Tampered)`.
  - **E4 `a_failed_put_leaves_no_seal`:** `fail_next("PUT", 500, 1, "mk-e4")` on the first pool blob: `Err(S3 { code: "status", status: Some(500) })`; `sets()` lists the set with no seal; the work directory is empty.
  - **E5 `no_secret_leaks`:** in E4, the `Display` and `Debug` of the error, the `Debug` of the target, and a captured log hold no `mk-e4`, no `X-Amz-`, not the S3 secret and no base64url text of the backup key.
  - **E6 `no_key_no_request`:** a `SetSource` with no `key_check` on the S3 target: `Err(NoKey)` and `count("PUT")` is 0.

- [ ] **Step 2: Add the names with wrong bodies** (each `Target` method of `S3Target` gives `Err(Io(Other))`), run `cargo test -p ferrobase-backup --features test-support --test s3_set` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase-backup --features test-support` — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit** with the security checks in the body (E1: no plain byte on S3; E3: another key, a moved object or a moved blob does not open; E4: a failed set has no seal; E5: no secret leaks; E6: no request without the key):

```bash
git add crates/ferrobase-backup
git commit -m "backup: the S3 target with encrypted sets and pool"
```

### Task 6: The prune **[Security]**

**Files:**
- Create: `crates/ferrobase-backup/src/prune.rs`, `crates/ferrobase-backup/tests/prune.rs`
- Modify: `crates/ferrobase-backup/src/{lib.rs,writer.rs,target.rs,s3_target.rs}`

**Interfaces:**
- Consumes: Tasks 3 and 5.
- Produces:

```rust
// crates/ferrobase-backup/src/prune.rs
/// What a prune did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PruneReport { pub sets_deleted: u64, pub unsealed_deleted: u64, pub blobs_deleted: u64, pub pool_skipped: bool }
/// The prune of ruling 15. `current` is the set of this run (never deleted, also with no seal).
///
/// # Errors
/// A target failure while it deletes; a failure to read a kept set gives `pool_skipped: true`, not an error.
pub async fn prune(target: &dyn Target, keep: usize, current: Option<&SetId>, key: Option<&BackupKey>) -> Result<PruneReport, BackupError>;
/// A sealed set that checks: its manifest (the stored bytes against the seal, then parsed; decrypted with `key` on an
/// encrypted target).
pub async fn read_sealed_manifest(target: &dyn Target, set: &SetId, key: Option<&BackupKey>) -> Result<Manifest, BackupError>;
```

**Rules:**
- `prune`: `sets()`; the sealed ids in order; keep the last `keep` (`keep >= 1`; 0 is treated as 1); each older sealed set: `delete_set`; each unsealed set other than `current`: `delete_set`. Then the pool: for each kept set, `read_sealed_manifest` and `get_set_file("blobs.txt")` into a work file, checked against the manifest entry (size and SHA-256); then a merge: each kept list is read line by line (each line 64 lower-case hex and strictly greater than the line before, else the list is bad); the pool is read with `pool_page` from the start; a pool hash that is smaller than the smallest head of the kept lists is deleted, an equal one is kept and the lists that have it move on. A bad, missing or unreadable kept list stops the pool part with `pool_skipped = true` before the first pool delete, and one `warn` line `event = "backup_prune_skipped"` with `code`. A `pool_delete` that fails stops the prune with its error (the rest is pruned next time).
- `read_sealed_manifest`: `get_seal` (none: `BackupError::NotSealed`), `get_manifest_stored`, `seal_text(stored) == seal` (else `Tampered`), on an encrypted target `SealReader` with the name `<set>/manifest.json` (needs `key`: else `NoKey`), then `Manifest::parse`, and its `id` must equal `set` (else `BadManifest`).
- `write_set` does NOT prune: the caller (the service, the pre-migration step, the command) calls `prune` after it with `current = Some(&report.set)`. `LocalTarget` gets a blocking form `prune_blocking` for the pre-migration step (the same code over the blocking methods).

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; the local target and the S3 target of Tasks 3 and 5 with the test S3 server; each directory a 0700 tempdir.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase-backup/tests/prune.rs` (each test runs on the local target and on the S3 target, by a helper `both(|target| …)`):
  - **N1 `keep_the_newest`:** four sets (`at` 1, 2, 3, 4 minutes; the blobs differ: set 1 names `A`, set 2 `A B`, set 3 `B C`, set 4 `C D`); `prune(keep = 2)`: `sets_deleted == 2`; `sets()` is sets 3 and 4; the pool holds `B C D` (`A` is gone, `B` stays: set 3 names it).
  - **N2 `a_blob_of_a_kept_set_stays`:** the twin of N1 with keep 3: the pool holds `A B C D` minus nothing that set 2, 3 or 4 names (`A` stays: set 2 names it).
  - **N3 `unsealed_sets_go`:** a set whose seal was deleted by the test (a crash leftover) and a set `current` with no seal: the first is deleted (`unsealed_deleted == 1`), `current` stays.
  - **N4 `a_seal_goes_first`:** on the local target, a `delete_set` whose file removal fails after the seal (the test makes `sets/<id>/db.sqlite` a directory with a file in it, so its removal fails): the error is returned, the set has no seal, and `sets()` gives it with `false`.
  - **N5 `a_bad_kept_list_skips_the_pool`:** one byte of the kept set 4's `blobs.txt` changed (local) or one byte of its object (S3): `pool_skipped == true`, `blobs_deleted == 0`, the pool still holds `A` (no blob deleted). A kept `blobs.txt` that is not sorted (the test writes a list in reverse with a manifest and a seal that match it): `pool_skipped == true`.
  - **N6 `a_changed_manifest_is_not_a_set`:** a manifest whose one byte was changed (the seal no longer matches): `read_sealed_manifest` is `Err(Tampered)`; such a set is kept by `prune` as a sealed set but the pool part is skipped (`pool_skipped`), so nothing it names is lost.
  - **N7 `pages_of_the_pool`:** 2 500 pool blobs (made directly in the pool by the test, small bytes), one kept set naming 1 250 of them (every second): after `prune`, exactly the 1 250 named blobs stay (the pool walk spans three pages).

- [ ] **Step 2: Add `prune` that gives `Ok(PruneReport::default())`**, run `cargo test -p ferrobase-backup --features test-support --test prune` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase-backup --features test-support` — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit** with the security checks in the body (N2: a blob that a kept set names is never deleted; N5, N6: a kept list that does not check stops each pool delete; N3: only leftovers and old sets go; N4: a seal goes first):

```bash
git add crates/ferrobase-backup
git commit -m "backup: the prune keeps the newest sets and each blob that they name"
```

### Task 7: The restore **[Security]**

**Files:**
- Create: `crates/ferrobase-backup/src/restore.rs`, `crates/ferrobase-backup/tests/restore.rs`, `crates/ferrobase-auth/tests/key_fits.rs`
- Modify: `crates/ferrobase-backup/src/{lib.rs,error.rs}`, `crates/ferrobase-auth/src/secrets.rs`

**Interfaces:**
- Consumes: Tasks 1 to 6; facts F11, F16.
- Produces:

```rust
// crates/ferrobase-auth/src/secrets.rs
/// How the master key of a data directory fits a database file (1e-6 ruling 19).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyFit { Fits, NoWrappedSecrets, NoKey, OtherKey }
/// Compares the master key of `data` (`FERROBASE_SECRET_KEY` of `env`, else `<data>/secret.key`) with
/// `_meta('auth_key_check')` of the database `file`. Makes no file, takes no lock, opens `file` with
/// `connection::open_unchanged`.
///
/// # Errors
/// `storage` when the key or the file cannot be read (the message holds no key byte).
pub fn key_fits(data: &std::path::Path, env: &crate::EnvValues, file: &std::path::Path) -> AuthResult<KeyFit>;

// crates/ferrobase-backup/src/restore.rs
/// The inputs of a restore (ruling 18).
pub struct RestoreArgs<'a> {
    pub target: &'a dyn Target,
    pub set: SetId,
    /// The data directory, which the caller holds with its lock.
    pub data: &'a std::path::Path,
    pub replace: bool,
    pub key: Option<&'a BackupKey>,
    pub parts: &'a BackupParts,
    pub at_ms: i64,
}
/// What a restore did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreReport {
    pub set: SetId, pub kind: Kind, pub old_database_id: String, pub new_database_id: String,
    pub blobs: u64, pub blobs_restored: u64, pub blobs_present: u64,
    /// The directory where the old `db/` and parts went (`--replace`), if any.
    pub replaced: Option<std::path::PathBuf>,
}
/// Restores a sealed set into the data directory (ruling 18).
///
/// # Errors
/// `BackupError::{NotSealed, Tampered, WrongKey, NoKey, BadManifest, BlobMissing, BlobCorrupt, Integrity, Exists, Io, S3, …}`.
/// Each error before the switch leaves the data directory as it was, except blobs added to `<data>/files` (each checked).
pub async fn restore(args: RestoreArgs<'_>) -> Result<RestoreReport, BackupError>;
// error.rs: `#[error("a database exists in the data directory: give --replace to move it aside")] Exists`, `PartMissing { name }`.
```

**Rules:**
- `key_fits`: the env first, then the file (the read rules of `read_key_file`: no link, mode 0600, own user, 32 bytes; a missing file is `NoKey`; the marker of a rotation to env is `NoKey`); the database is read with `connection::open_unchanged(file, false)`: no keyed row (the query of `has_keyed_rows`) → `NoWrappedSecrets`; a check value equal (`ct_eq`) → `Fits`; else `OtherKey`. It calls no function that makes a key.
- `restore`: (1) `<data>/db/data.sqlite` exists and not `replace` → `Exists`, before any read of the target; (2) `read_sealed_manifest` (Task 6); its kind; (3) the staging directory `<data>/restore/<set>/` (0700; kept between runs); (4) `db.sqlite`, `blobs.txt` and each `parts/<name>` of the manifest: when a staged file exists and its size and SHA-256 equal the entry, it is kept; else it is removed and `get_set_file` writes it again (max bytes = the entry's size), and its hash and size must equal the entry (else `Tampered`); a part of the manifest that `parts` does not register is `PartMissing { name }`; (5) the staged database: `connection::open_with_flags(READ_ONLY)` and `PRAGMA integrity_check(16)` = `ok` (else `Integrity`); (6) `blobs.txt` line by line (64 hex, in order, else `BadManifest`; the line count must equal `count`): `LocalBlobs::at(<data>/files)`; `exists` → present; else `pool_get` into a temp of `<data>/files/tmp` (max bytes `MAX_BLOB_BYTES` = 100 GiB, the largest upload of 1e-2), its SHA-256 must equal the line (else `BlobCorrupt`; `NotFound` → `BlobMissing`), then `LocalBlobs::put`; (7) the staged database, opened read-write: `replace_database_id` (the old and new ids), `DELETE FROM _file_store` (a static statement; a missing table is not an error), `PRAGMA journal_mode = DELETE`, `PRAGMA integrity_check(16)`, close, `sync_all`; (8) the switch of ruling 18 (renames on one file system: `replaced/<YYYYMMDDTHHMMSSZ>/` from `at_ms`, a second `replaced` of the same second gets `-2`, `-3`; each rename then a sync of both directories); (9) the staging directory goes (the staged database moved; the rest removed). The restore logs one `info` line `event = "backup_restored"` with `kind` and the counts.
- The restore never calls `remove_*` on a path outside `<data>/restore/` and `<data>/files/tmp/` (a reviewer checks it by a search of the module).

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; each data directory, target and key file in a 0700 tempdir; S3 cases with the test S3 server.

- [ ] **Step 1: Write the failing tests.**
  - `crates/ferrobase-auth/tests/key_fits.rs`: **KF1:** a database with a check value of key A and a TOTP row; `secret.key` = A → `Fits`; = B → `OtherKey`; no file → `NoKey`; `FERROBASE_SECRET_KEY` of the env = A with the file B → `Fits` (the env wins); a database with no keyed row → `NoWrappedSecrets`. **KF2:** in each case, the directory has no new file after the call (a listing before and after), and no `-wal` or `-shm` of the database file was made.
  - `crates/ferrobase-backup/tests/restore.rs` (helpers: a source data directory with a `Database`, three uploads, a probe part; a set on a local target and on an S3 target; an empty 0700 restore data directory):
    - **R1 `a_restore_gives_the_data_and_a_new_id`:** local and S3: `restore` into an empty directory: `<data>/db/data.sqlite` opens with the three `_files` rows; each blob is in `<data>/files/sha256/…` with its bytes; the probe part's file is at its place; `new_database_id != old_database_id` and `old_database_id` is the source's id; `_file_store` has no row; `<data>/restore` is gone; `blobs_restored == 3`.
    - **R2 `a_changed_byte_fails_before_anything_moves`:** for each of: one byte of `db.sqlite`, of `blobs.txt`, of the part, of `manifest.json` (local; the S3 twin changes one byte of each object), of a pool blob: `restore` fails (`Tampered` for a set file or the manifest, `BlobCorrupt` for a local pool blob, `Tampered` for an S3 pool blob); `<data>/db` does not exist; no file of `<data>` other than `restore/` and checked blobs in `files/` was made. The twin: the same set unchanged restores.
    - **R3 `another_key_fails`:** the S3 set and a `BackupKey` of other bytes: `Err(WrongKey)`; no `<data>/db`; and the staging directory holds no file of plain bytes.
    - **R4 `an_existing_database_needs_replace`:** a data directory with a database (marker row `mk-r4`), a `secret.key` and `db/logs.sqlite`: without `replace`: `Err(Exists)` and the target saw no request (S3: `count("GET") == 0`); with `replace`: the old `db/` is at `replaced/<time>/db` with its marker row and its `logs.sqlite`; `secret.key` is unchanged; the new database is in place.
    - **R5 `a_bad_name_never_becomes_a_path`:** a set whose manifest (with a matching seal, and on S3 encrypted with the right key) names the part `parts/../../secret.key`: `Err(BadManifest)` and `secret.key` is unchanged; a `blobs.txt` line `../../../etc/passwd` padded to 64 bytes with a matching hash in the manifest: `Err(BadManifest)`.
    - **R6 `a_cut_restore_resumes`:** a target `pool_get` that fails on the second blob (a local pool blob made unreadable: mode 0000; the S3 twin `fail_next("GET", 500, 1, …)` on that blob): the first run fails with no `<data>/db`; the staged files and the first blob are kept; the second run (fault removed) restores, gets each staged file from the staging directory (the S3 count of `GET` for set files does not grow), and `blobs_present == 1`.
    - **R7 `a_missing_blob`:** a pool blob deleted by the test: `Err(BlobMissing { .. })`, no `<data>/db`.
    - **R8 `a_db_only_set`:** a pre-migration set restores the database and adds no blob.

- [ ] **Step 2: Add the names with wrong bodies** (`restore` gives `Err(NotSealed)`; `key_fits` gives `NoKey`), run `cargo test -p ferrobase-backup --features test-support --test restore` and `cargo test -p ferrobase-auth --features test-support --test key_fits` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase-backup --features test-support`, `cargo test -p ferrobase-auth --features test-support --test key_fits --test secrets` — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit** with the security checks in the body (R2, R3, R7: each hash and the key are checked before anything is replaced; R4: an existing database moves aside only with `--replace` and is never deleted; R5: no path from a manifest; R6: a cut restore resumes with no loss; KF2: the key check makes no file):

```bash
git add crates/ferrobase-backup crates/ferrobase-auth
git commit -m "backup: the restore checks each hash, then switches the database with a new id"
```

## Stage B: the binary

### Task 8: The keys `backup.*` and the backup key **[Security]**

**Files:**
- Create: `crates/ferrobase/src/backup_settings.rs`, `crates/ferrobase/tests/backup_keys.rs`
- Modify: `crates/ferrobase-config/src/registry.rs`, `crates/ferrobase-config/src/layers.rs`, `crates/ferrobase-config/tests/layers.rs`, `crates/ferrobase/src/file_settings.rs` (`s3_keys_of`), `crates/ferrobase/src/store_service.rs` (`AuthS3Secret::of(auth, key)`), `crates/ferrobase/src/serve_settings.rs`, `crates/ferrobase/src/config_command.rs`, `crates/ferrobase/src/lib.rs` (`Settings::backup`), `crates/ferrobase/src/main.rs` (resolve), `crates/ferrobase/src/files_command.rs` (the new `AuthS3Secret::of` form), `crates/ferrobase/Cargo.toml` (`ferrobase-backup`), `crates/ferrobase/tests/serve_settings.rs`, `crates/ferrobase/tests/config_cli.rs`

**Interfaces:**
- Consumes: Tasks 1 and 5; facts F18 to F21.
- Produces:

```rust
// crates/ferrobase-config/src/registry.rs
impl Registry {
    /// Allows the one env name `name`: it is not a key, and the section check does not refuse it (1e-6 ruling 3).
    pub fn allow_env_name(&mut self, name: &'static str);
    /// True when `name` was allowed by `allow_env_name`.
    pub fn is_allowed_env_name(&self, name: &str) -> bool;
}

// crates/ferrobase/src/file_settings.rs
/// The S3 keys of a section (`files.s3` or `backup.s3`): the rules of 1e-5 with the key names of that section.
pub fn s3_keys_of(layers: &Layers, registry: &Registry, section: &str, why: &str) -> anyhow::Result<ferrobase_s3::S3Config>;

// crates/ferrobase/src/store_service.rs
impl AuthS3Secret { pub fn of(auth: &Arc<Auth>, key: &'static str) -> Arc<AuthS3Secret>; }

// crates/ferrobase/src/backup_settings.rs
pub use ferrobase_backup::BACKUP_KEY_ENV;
/// The env name of the S3 secret of the backups, for the commands with no database (ruling 17).
pub const S3_SECRET_KEY: &str = "backup.s3.secretAccessKey";
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackupTargetChoice { Local { dir: PathBuf }, S3(Box<ferrobase_s3::S3Config>) }
/// The settings of the backups (ruling 23).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupSettings {
    /// The schedule text, checked by `CronSpec::parse` (kept as text for `config show`).
    pub schedule: Option<String>,
    pub target: BackupTargetChoice,
    pub keep: usize,
    pub s3_keys_unused: bool,
}
impl BackupSettings {
    pub const KEYS: &'static [KeySpec];
    /// The settings of `data` (the default `backup.dir` is `<data>/backups/local`).
    pub fn resolve(layers: &Layers, registry: &Registry, data: &Path) -> anyhow::Result<BackupSettings>;
    /// The parsed schedule.
    pub fn cron(&self) -> Option<ferrobase_js::CronSpec>;
}
/// The backup key of the env or the `.env` file, if set (ruling 3). A bad text is an error that names the env name only.
pub fn backup_key(env: &ferrobase_config::EnvValues) -> anyhow::Result<Option<ferrobase_backup::BackupKey>>;
/// The S3 secret of the backups from the env and `.env` only (ruling 17).
pub struct EnvS3Secret { /* Zeroizing<String> or none */ }
impl EnvS3Secret { pub fn of(env: &ferrobase_config::EnvValues) -> Arc<EnvS3Secret>; }
impl ferrobase_s3::S3Secret for EnvS3Secret { /* generation 0 */ }
```

**Rules:**
- `allow_env_name` stores the exact name; `layers.rs` (the check of fact F18) skips a name that `is_allowed_env_name` gives. `serve_settings::registry_with` and `dev_registry` call `allow_env_name(BACKUP_KEY_ENV)`; `dev_registry` also ignores the env names of `BackupSettings::KEYS`; `registry_with` chains `BackupSettings::KEYS`.
- `s3_keys_of`: the body of `resolve_s3` with the names `<section>.endpoint`, `.bucket`, `.accessKeyId`, `.region`, `.prefix`, `.pathStyle` (`files.s3.redirect` stays in `FileSettings`); `resolve_s3` calls it with `files.s3`. Its messages name the key of the section, its source and the rule, never a value.
- `AuthS3Secret` keeps `key: &'static str`; `store_service` and `files_command` pass `SECRET_KEY`.
- `BackupSettings::KEYS` (each `Place::Deployment` but the secret `backup.s3.secretAccessKey` = `Place::Secret`): `backup.schedule`, `backup.target`, `backup.dir`, `backup.keep`, `backup.s3.endpoint`, `backup.s3.region`, `backup.s3.bucket`, `backup.s3.prefix`, `backup.s3.pathStyle`, `backup.s3.accessKeyId`, `backup.s3.secretAccessKey` (11 keys, 1 secret).
- `resolve`: `backup.schedule` → `CronSpec::parse` (an error: the refusal with the key, the source and `CronError`'s text, which names the field and its text: a schedule is not a secret); a schedule that never matches (`next_after(0)` is `None`) is refused. `backup.target` `local` (default) or `s3`. `backup.dir`: absolute (else refused), not the data directory, not below `<data>/db` or `<data>/files` (compared after `Path::components` normalization; no file system read). `backup.keep` by `whole(…, 1, 1000)`, default 7. With `s3`: `s3_keys_of(…, "backup.s3", "when backup.target is s3 (…)")`. With `local` and a `backup.s3.*` key set: `s3_keys_unused = true`.
- `backup_key`: `env.get(BACKUP_KEY_ENV)` → `BackupKey::parse`; an error → `anyhow!("{BACKUP_KEY_ENV} of {place}: {KeyError}")` with `place` the process environment or the `.env` file.
- `EnvS3Secret::of`: `env.get(Registry::env_name(S3_SECRET_KEY))` into `Zeroizing<String>`; hand-written `Debug` with no value.
- `Settings` (lib.rs) gets `pub backup: backup_settings::BackupSettings` (default: no schedule, local at `<data>/backups/local`, keep 7: the `Default` takes no data directory, so the default `dir` is empty and `resolve` fills it; `serve` always resolves). `main.rs` (fact F19) resolves it next to `FileSettings`. `config_command::entries` resolves it into `Defaults`; `default_of` has an arm for each key (`backup.dir` shows `<data>/backups/local` as derived text).
- `serve` with `backup.target = s3` and a schedule checks, at its start (Task 10 calls it): `backup_key` is `Some` (else stop: "set FERROBASE_BACKUP_KEY (base64url of 32 bytes; `ferrobase backup new-key` makes one) for backup.target = s3").

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; each data directory a 0700 tempdir; env values are given to `Layers`/`EnvValues` in the test or to a child with `Command::env`.

- [ ] **Step 1: Write the failing tests.**
  - `crates/ferrobase-config/tests/layers.rs`: **`an_allowed_env_name_is_not_refused`:** a registry with the section `probe` and `allow_env_name("FERROBASE_PROBE_KEY")`: the env name passes the check; `FERROBASE_PROBE_KEYS` still stops it (the twin).
  - `crates/ferrobase/tests/backup_keys.rs`: **G1 `the_defaults`:** with no key: no schedule, `Local { dir: <data>/backups/local }`, keep 7. **G2 `each_rule`:** a table: `backup.schedule = "61 * * * *"` (refused; the message names `backup.schedule` and the field), `"0 0 30 2 *"` (refused: never), `backup.target = "ftp"`, `backup.dir = "rel/x"`, `backup.dir = <data>/db/x`, `backup.dir = <data>`, `backup.keep = 0`, `1001`, `backup.target = "s3"` with no endpoint (the message names `backup.s3.endpoint`) → each refused with the key and its source; `backup.target = "s3"` with the S3 keys gives `S3(config)` with prefix and region. **G3 `the_env_name_of_the_key`:** the child `ferrobase config show --data <d>` (it loads the registry of `serve` and checks the env names) with `FERROBASE_BACKUP_KEY` set exits 0, and its output holds no text of the key; with `FERROBASE_BACKUP_KEYS` set it exits 1 and names that env name. **G4 `a_bad_key_text_is_not_printed`:** `backup_key` of an `EnvValues` with `FERROBASE_BACKUP_KEY=mk-g4-not-a-key` gives an error whose text names `FERROBASE_BACKUP_KEY` and holds no `mk-g4`; with a valid key it gives `Some`, and its `Debug` holds no key text. **G5 `the_s3_secret_of_the_env`:** `EnvS3Secret::of` of `FERROBASE_BACKUP_S3_SECRET_ACCESS_KEY=mk-g5` gives `mk-g5` from `secret()`, and its `Debug` holds no `mk-g5`.
  - `crates/ferrobase/tests/serve_settings.rs` `s3`: the count becomes `44 + 26 + 8 + 9 + 5 + 11 + 5 + 9 + 11`, a `backup.` count of 11, and the secret keys `["backup.s3.secretAccessKey", "files.s3.secretAccessKey", "log.sentry.dsn", "mail.smtp.password"]`.
  - `crates/ferrobase/tests/config_cli.rs` `x1`: 124 lines with ` = ` (114 and the 10 keys of `backup.*` that are not secret), and the lines `backup.s3.secretAccessKey: not set` and `backup.keep = 7  # the default`.

- [ ] **Step 2: Add the names with wrong bodies** (`allow_env_name` does nothing; `BackupSettings::resolve` gives the defaults for each input; `backup_key` gives `Ok(None)`), run `cargo test -p ferrobase-config --test layers`, `cargo test -p ferrobase --features test-support --test backup_keys --test serve_settings --test config_cli` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase-config`, `cargo test -p ferrobase --features test-support --test backup_keys --test serve_settings --test config_cli --test config_secret_cli --test file_keys --test files_migrate_cli --test files_s3_serve --test dev_backend` — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit** with the security checks in the body (G4, G5: no key text and no secret in a message or a `Debug`; G3: only the exact env name of the key passes the section check; G2: a bad value stops the start with no value printed):

```bash
git add crates/ferrobase-config crates/ferrobase
git commit -m "ferrobase: the keys backup.* and the env name FERROBASE_BACKUP_KEY"
```

### Task 9: The set before a migration

**Files:**
- Create: `crates/ferrobase/tests/backup_pre_migration.rs`
- Modify: `crates/ferrobase/src/backend.rs` (`PreMigration`, `after_open`, `finish_backend`), `crates/ferrobase/src/lib.rs` (the `serve` call)

**Interfaces:**
- Consumes: Tasks 2, 3 and 6; facts F12, F13.
- Produces:

```rust
// crates/ferrobase/src/backend.rs
/// The set before a migration (ruling 11): `serve` gives it; `dev` and `test-server` give `None`.
#[derive(Debug, Clone)]
pub(crate) struct PreMigration {
    /// `<data>/backups/pre-migration`.
    pub(crate) root: PathBuf,
    /// The sets that the prune keeps: 3.
    pub(crate) keep: usize,
}
pub(crate) const PRE_MIGRATION_KEEP: usize = 3;
// finish_backend(opened, inputs, auth, file_settings, mail_settings, pre_migration: Option<&PreMigration>)
```

**Rules:**
- In `after_open`, the `with_writer` closure becomes: `let pending = ferrobase_migrate::status(conn, &migrations)?`; when `pre_migration` is `Some` and some package has a pending file and some package has an applied migration: `LocalTarget::open(&root)` (an error: the closure returns it), `write_db_only_set_blocking(&*conn, now_ms, Kind::PreMigration, env!("CARGO_PKG_VERSION"), &AtomicBool::new(false), &SystemPacer)`, `prune_blocking(keep = 3, current = the set)`, then one `info` line `event = "backup_set_done"`, `kind = "pre-migration"`; then `up_with`. A failure of the set or of the prune returns an error from the closure, which `after_open` maps to `StartFailure::Unchanged` with the message of ruling 11 and the error's code.
- `now_ms` is `database.now_ms()` read before the closure (the clock of the database: the test server's clock in a test).
- `serve` (`lib.rs`) passes `Some(&PreMigration { root: data.join("backups").join("pre-migration"), keep: PRE_MIGRATION_KEEP })`; `dev` passes `None`.
- Nothing moves into `spawn_blocking`: the set runs on the writer inside the synchronous `finish_backend` (fact F12).

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; each child process has a 0700 data directory and its own app copy; the order of events comes from the stderr lines of the child, read through a channel.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase/tests/backup_pre_migration.rs` (helpers: `example_copy()`; a second migration file added to the copy of the app, whose first statement is `CREATE TABLE mk_p (x INTEGER)` followed by `INSERT INTO mk_p VALUES (1)`):
  - **P1 `a_new_database_makes_no_set`:** the first `serve` of an empty data directory (all migrations pending, none applied): no `<data>/backups/pre-migration/sets` entry.
  - **P2 `a_pending_migration_makes_a_set_first`:** `serve` once and stop; add the migration file; `serve` again and stop: one sealed set of kind `pre-migration` exists; its `db.sqlite` has the ledger without the new file and no table `mk_p`; the live database has `mk_p`; the stderr line with `event=backup_set_done` and `kind=pre-migration` comes before the line `migrations applied`. The twin: a third start with no new file makes no new set.
  - **P3 `the_last_three_stay`:** four starts, each with one more migration file: three sealed sets remain, the newest three by id.
  - **P4 `a_failed_set_stops_the_start_before_the_migration`:** the root `<data>/backups/pre-migration` is a file (not a directory) before the second start: the start exits 1 with `backup_failed`; the live database has no `mk_p` and its ledger lacks the new file. The twin: after the file is removed, the start migrates.
  - **P5 `the_lock_is_held`:** in P2, while the second start is held (`--test-hold-start` of the test binary is after `open_backend`; the set runs after it, in `finish_backend`), a `ferrobase data new-id --data <d>` is refused with the lock message (the data-directory lock is held through the set).
  - **P6 `dev_makes_no_set`:** a `dev` backend start (the `dev_backend` helpers) with a pending migration makes no set.

- [ ] **Step 2: Add `PreMigration` and the parameter with no effect**, run `cargo test -p ferrobase --features test-support --test backup_pre_migration` — Expected: FAIL on the assertions (P2, P3, P4).

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase --features test-support --test backup_pre_migration --test serve --test migrate --test data_step --test dev_backend --test files_serve`, `cargo test -p ferrobase-migrate` — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit:**

```bash
git add crates/ferrobase
git commit -m "ferrobase: serve makes a database-only set before a pending migration"
```

### Task 10: The scheduled service and the control ops

**Files:**
- Create: `crates/ferrobase/src/backup_service.rs`, `crates/ferrobase/tests/backup_service.rs`, `crates/ferrobase-auth/tests/control_extra.rs`
- Modify: `crates/ferrobase-auth/src/control.rs` (`ExtraOps`, dispatch), `crates/ferrobase-auth/src/service.rs` (`Auth::set_extra_ops`), `crates/ferrobase/src/lib.rs` (start and stop), `crates/ferrobase/src/backend.rs` (nothing but the use of `Backend::schema_version` if needed)

**Interfaces:**
- Consumes: Tasks 3 to 9; facts F14, F27, F28, F29.
- Produces:

```rust
// crates/ferrobase-auth/src/control.rs
/// Ops of another part of the server (1e-6 ruling 21). An op name of `names` must not be in `OPS`.
pub trait ExtraOps: Send + Sync {
    fn names(&self) -> &'static [&'static str];
    fn run<'a>(&'a self, actor: &'a Actor, op: &'a str, args: serde_json::Value)
        -> std::pin::Pin<Box<dyn std::future::Future<Output = AuthResult<serde_json::Value>> + Send + 'a>>;
}
// crates/ferrobase-auth/src/service.rs
impl Auth {
    /// Sets the extra ops once (a second call is ignored and gives false).
    pub fn set_extra_ops(&self, ops: std::sync::Arc<dyn ExtraOps>) -> bool;
}

// crates/ferrobase/src/backup_service.rs
/// The parts of this binary (ruling 13): empty today.
pub fn backup_parts() -> ferrobase_backup::BackupParts;
/// The backup service of a server (ruling 20).
pub struct BackupService { /* settings, data dir, database, files, auth (weak), clock, key, parts, mutex, cancel, schema version */ }
impl BackupService {
    /// Opens the target and checks it (an S3 target: the key, the secret, the probe). Synchronous parts run on the start.
    pub fn open(settings: &BackupSettings, data: &Path, database: Arc<Database>, files: Arc<Files>, auth: &Arc<Auth>,
                env: &EnvValues, schema_version: String) -> anyhow::Result<Arc<BackupService>>;
    /// One set of `kind` and its prune; `backup_running` when a set runs.
    pub async fn run_now(&self, kind: ferrobase_backup::Kind) -> Result<serde_json::Value, ferrobase_auth::AuthError>;
    /// The sealed sets of the target: `[{id, kind, at, bytes, blobs}]`.
    pub async fn list(&self) -> Result<serde_json::Value, ferrobase_auth::AuthError>;
    /// (feature `test-support`) The count of finished runs (`ok` or failed).
    #[cfg(feature = "test-support")] pub fn runs(&self) -> tokio::sync::watch::Receiver<u64>;
}
/// The task of the schedule; `end` sets the cancel flag, aborts and joins it.
pub struct BackupGuard { /* JoinHandle */ }
impl BackupGuard { pub async fn end(self); }
/// Starts the schedule task (none when `settings.schedule` is `None`).
pub fn start_schedule(service: &Arc<BackupService>, clock: Arc<dyn Clock>) -> BackupGuard;
/// The control ops `backup.now` and `backup.list`.
pub struct BackupOps(pub Arc<BackupService>);
impl ExtraOps for BackupOps { /* … */ }
```

**Rules:**
- `dispatch`/`run` of the control socket: an op that is not in `OPS` and is in `auth.extra_ops().names()` goes to `ExtraOps::run`; each other unknown op keeps its answer of today. The version check and the actor rules of 1c stay before it. The log line of `dispatch` keeps its form.
- `BackupService::open`: for `Local { dir }`: `LocalTarget::open(dir)` is NOT held open (its lock is per run: the service opens it at each run, so `backup list` of a CLI can read it between runs); the start checks once that it opens (an error stops the start). For `S3`: `backup_key(env)` must be `Some` (else stop, Task 8 message); `S3Target::new(config, AuthS3Secret::of(auth, S3_SECRET_KEY), database.clock(), key, <data>/backups/work)`; a missing secret stops the start with the key name; the probe of 1e-5 on a current-thread runtime of a scoped thread (the model of `open_files`, fact F22 of 1e-5): a 4xx stops the start, a 5xx, a time-out or a connect error is one `warn` line `backup_target_unreachable`. With `s3_keys_unused`: one `warn` line `backup_s3_keys_unused`.
- `run_now(kind)`: `try_lock` the mutex (held: `AuthError::new("backup_running", 409, "a backup runs now; try again when it ends")`); the cancel flag is reset; `ferrobase_backup::copy::open_source(<data>/db/data.sqlite)` in `spawn_blocking`; `write_set(target, SetSource { database, files: Some(&files), parts, kind, at_ms: clock.now_ms(), binary, schema_version: Some(..), key_check }, &cancel)`; `prune(target, keep, Some(&set), key)`; the answer of ruling 21. A failure: one `error` line `event = "backup_failed"`, `kind`, `code` (the `BackupError::code`), with the static message "a backup failed", and the answer `AuthError::new("backup_failed", 500, <the fixed text of the error>)`. The `runs` counter goes up at each end.
- `start_schedule`: a task: `loop { let Some(at) = spec.next_after(clock.now_ms()) else { break }; clock.sleep_until(at).await; if a run holds the mutex { warn "backup_skipped"; continue } run_now(Scheduled) }`. 
- `serve` (`lib.rs`): after `finish_backend` and the files router, `BackupService::open(…)` (synchronous, under the lock, as `open_files`), `auth.set_extra_ops(Arc::new(BackupOps(service.clone())))` before the control socket starts, `start_schedule(&service, database.clock())`. At the stop: `backup.end().await` first (before `trim.end()` and `control.stop()`), then the drop of the service before `database.close()`. `dev` and `test-server` have no backup service.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; the in-process tests use a `TestClock` and wait on `runs()`; the child tests read stderr through a channel; each directory a 0700 tempdir; the S3 cases use the test S3 server in the process of the test.

- [ ] **Step 1: Write the failing tests.**
  - `crates/ferrobase-auth/tests/control_extra.rs`: **X1:** a `TestAuth` with an `ExtraOps` of the name `probe.echo`: `dispatch` of `probe.echo` gives the result of the extra op; of `probe.other` gives the unknown-op answer of today; a second `set_extra_ops` gives false. **X2:** the extra op is not reached for a request of version 2 (the version answer).
  - `crates/ferrobase/tests/backup_service.rs` (in process: a `TestAuth`, a `Database`, `Files` with two uploads, a `TestClock`; `BackupSettings` with schedule `0 3 * * *` and a local target in a 0700 tempdir):
    - **S1 `the_schedule_makes_a_set_at_its_time`:** the clock at 02:59 UTC; after `start_schedule`, the clock moves to 03:00: `runs()` becomes 1 (under `HANG_GUARD`); one sealed set of kind `scheduled` with 2 blobs. Before the move, `runs()` is 0 (the twin).
    - **S2 `the_next_set_copies_only_new_blobs`:** after S1, one more upload, the clock to 03:00 of the next day: `runs()` 2; the second report has `blobs_copied == 1`, `blobs_present == 2`.
    - **S3 `one_set_at_a_time`:** a held store `open` (the `HeldStore` of Task 3 as the files store) during `run_now(Manual)`; a second `run_now(Manual)` gives `backup_running`; the release ends the first.
    - **S4 `keep_n`:** `keep = 2` and four runs: two sealed sets remain.
    - **S5 `the_stop_ends_a_set`:** a held store `open` during a scheduled run; `BackupGuard::end()` returns (under `HANG_GUARD`) after the release; the set has no seal; the next `run_now` prunes it (`unsealed_deleted == 1`) and completes.
    - **S6 `a_failed_set_is_one_error_line`:** the files store fails its `open` (`NotFound`): a captured log has one `error` line with `event = "backup_failed"`, `kind = "scheduled"`, `code = "blob_missing"`, and no hash longer than 12 characters; `runs()` grew; the next time runs again (the clock moves one more day: `runs()` grows again).
    - **S7 `an_s3_target_needs_the_key`:** `BackupService::open` with `target = s3` and no backup key: an error that names `FERROBASE_BACKUP_KEY`; with the key and a 403 probe (`fail_next("HEAD", 403, 1, …)`): an error that names the bucket and the key names, never a value; with a 503 probe: `Ok`, and one `warn` line `backup_target_unreachable`.
    - **S8 `the_control_op`:** a child `serve` of the example app with `--set backup.dir=<abs dir>` (no schedule). The test sends the op `backup.now` through `ferrobase_auth::control::call` (the CLI comes in Task 11) and gets `{set, kind: "manual", …}`. The set is sealed in the directory, and the op `backup.list` gives it.

- [ ] **Step 2: Add the names with wrong bodies** (`run_now` gives `Ok(json!({}))` and writes nothing; `start_schedule` starts no task; `ExtraOps` is never consulted), run `cargo test -p ferrobase-auth --features test-support --test control_extra`, `cargo test -p ferrobase --features test-support --test backup_service` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase-auth --features test-support --test control_extra --test control`, `cargo test -p ferrobase --features test-support --test backup_service --test serve --test dev_backend --test auth_cli --test config_secret_cli --test log_serve` — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit:**

```bash
git add crates/ferrobase-auth crates/ferrobase
git commit -m "ferrobase: scheduled backups and the control ops backup.now and backup.list"
```

### Task 11: The commands `ferrobase backup` **[Security]**

**Files:**
- Create: `crates/ferrobase/src/backup_command.rs`, `crates/ferrobase/tests/backup_cli.rs`
- Modify: `crates/ferrobase/src/main.rs` (`Command::Backup`, `BackupCommand`, `json()`, `default_log_filter`), `crates/ferrobase/src/lib.rs` (`pub mod backup_command`)

**Interfaces:**
- Consumes: Tasks 5 to 10; facts F26, F28.
- Produces:

```rust
// crates/ferrobase/src/backup_command.rs
/// Where a command reads sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum SetPlace { Target, PreMigration }   // the flag `--from target|pre-migration`
/// The commands of ruling 22.
#[derive(Debug, Clone)]
pub enum BackupCommand {
    Now { data: PathBuf, config: Option<PathBuf>, env_file: Option<PathBuf>, public_url: Option<String>, app: Option<PathBuf>, json: bool },
    List { data: PathBuf, from: SetPlace, config: Option<PathBuf>, env_file: Option<PathBuf>, json: bool },
    Restore { set: String, data: PathBuf, from: SetPlace, replace: bool, config: Option<PathBuf>, env_file: Option<PathBuf>, json: bool },
    NewKey,
}
/// Runs a command.
///
/// # Errors
/// A failure to read the arguments; each other failure is an `Outcome` with exit 1.
pub async fn run(command: BackupCommand) -> anyhow::Result<crate::migrate::Outcome>;
```

**Rules:**
- `now`: `control::reach(data)`: `Socket` → the op `backup.now` and its answer; `Direct(lock)` → `secure_data`, the layers, `BackupSettings::resolve`, `open_direct` (the auth service, for the S3 secrets of the files store and of the target), a `Files` service of the database with the store of `_file_store` (the code of `files_command`: local, or the configured S3 store with the same identity), then the code of `BackupService::run_now(Manual)` with `schema_version: None`; the lock goes last. Output: `set <id> (<kind>): <bytes> bytes, <n> blobs (<copied> copied, <present> present); pruned <m> sets` or the JSON of the answer.
- `list`: reads the settings (no lock, no database: the layers of `--config`/`<data>/ferrobase.toml` and the env); the target (`Target` from the settings, `PreMigration` = `<data>/backups/pre-migration`); for an S3 target the key and `EnvS3Secret` (ruling 17); `LocalTarget::open` of a target that a run holds is `Running` → the command reads the directory with a read-only form (`LocalTarget::open_read_only`: no lock, no make, no emptying of `work/`; add it in this task with a test) so a list works beside a running server. Each sealed set's manifest is read (`read_sealed_manifest`); a set that does not check is listed with `"status": "damaged"`. Output: one line per set `<id>  <kind>  <UTC time>  <bytes> bytes  <blobs> blobs` or JSON `{sets: [...]}`.
- `restore`: `secure_data`; `control::reach(data)`: `Socket` → `server_running`; `Unreachable` → its answer; `Direct(lock)` → `SetId::parse(set)` (else `invalid_request`, the text of the argument is not echoed when it is not of the form: "a name that is not a set id"); the settings and the target as in `list` (an S3 target with no backup key: `invalid_request` naming `FERROBASE_BACKUP_KEY`; no S3 secret: naming `FERROBASE_BACKUP_S3_SECRET_ACCESS_KEY`); `restore(RestoreArgs { parts: &backup_parts(), at_ms: SystemClock, … })`; then `key_fits(data, env, <data>/db/data.sqlite)` and the text of ruling 19. Before the work, it prints on stderr: `the restore replaces the database of <data>; the blobs are added to <data>/files; secret.key and .env are not in a set` (and with `--replace`: `the old database goes to <data>/replaced/`). Output: `restored <id> (<kind>): <n> blobs (<restored> restored, <present> present); new database id <hex>` and the key text; JSON `{set, kind, databaseId, blobs, blobsRestored, blobsPresent, replaced, masterKey: "fits"|"no_wrapped_secrets"|"missing"|"other"}`.
- `new-key`: `BackupKey::generate()`; stdout `FERROBASE_BACKUP_KEY=<text>\n`; stderr `keep this key apart from the backups: a lost key loses each S3 set`.
- `main.rs`: `Backup { #[command(subcommand)] command: BackupCli }` with doc comments that state rulings 18, 19, 22 in short; `Command::json()` and `default_log_filter` (`"warn"`) list each.
- No output holds a key text other than `new-key`'s stdout, an S3 secret, a URL with a query, or an S3 body.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; the binary runs with `exit_output`; the in-process `S3Server` (`SystemClock`); env values through `Command::env`; each directory a 0700 tempdir.

- [ ] **Step 1: Write the failing tests** `crates/ferrobase/tests/backup_cli.rs` (a data directory with two uploads made by a `serve` of the example app that is then stopped; `--set backup.dir=<abs>` through a `ferrobase.toml` of the data directory):
  - **L1 `now_list_restore_local`:** `backup now --data <d> --json` (no server: the direct path) exits 0 with a set id; `backup list --data <d> --json` lists it; `backup restore <id> --data <new> --json` into an empty 0700 directory exits 0 with a `databaseId` other than the source's and `masterKey: "missing"`; the stdout text form names `ferrobase auth reset-secrets --yes` and each loss of ruling 19; a `serve` with `<new>` and the source's `secret.key` copied in starts and serves both files.
  - **L2 `now_through_the_server`:** with the local `serve` running, `backup now --data <d>` exits 0 and the server's log has `backup_set_done` with `kind=manual`; `backup list` works while the server runs.
  - **L3 `restore_is_refused_beside_a_server`:** with `serve` running: `backup restore <id> --data <d> --replace` exits 1 with `server_running`, and the database is unchanged (a marker row stays).
  - **L4 `replace_moves_the_old_database`:** after the stop: without `--replace` exit 1 naming `--replace`; with it, exit 0; `<d>/replaced/<time>/db/data.sqlite` holds the marker row; `<d>/secret.key` is unchanged; `masterKey: "fits"`.
  - **L5 `an_s3_target`:** with `backup.target = s3` keys, `FERROBASE_BACKUP_KEY` and `FERROBASE_BACKUP_S3_SECRET_ACCESS_KEY` in the env of each child: `now`, `list`, `restore` work; with another `FERROBASE_BACKUP_KEY` the restore exits 1 with `wrong_key` and no `<new>/db`; with no key: exit 1 naming `FERROBASE_BACKUP_KEY`.
  - **L6 `no_secret_in_any_output`:** in each run of L1 to L5, stdout and stderr hold no backup key text (except the stdout of `new-key`), no S3 secret, no `X-Amz-`; `new-key` prints one line `FERROBASE_BACKUP_KEY=` with 43 characters of base64url, and two runs differ.
  - **L7 `a_bad_set_argument`:** `backup restore ../../etc --data <new>` exits 1 with `invalid_request` and the output does not hold `../../etc`; `backup restore 20261214T030000Z-manual-00000000 --data <new>` (no such set) exits 1 with `not_sealed`.
  - **L8 `a_pre_migration_set`:** after the pre-migration set of Task 9's P2 shape, `backup list --from pre-migration` lists it, and `restore --from pre-migration --replace` puts back the database before the migration (no table `mk_p`).

- [ ] **Step 2: Add the command that prints `nothing` and exits 0 for each form**, run `cargo test -p ferrobase --features test-support --test backup_cli` — Expected: FAIL on the assertions.

- [ ] **Step 3: Implement** by the rules.

- [ ] **Step 4: Run** `cargo test -p ferrobase --features test-support --test backup_cli --test backup_service --test backup_pre_migration --test files_migrate_cli --test auth_cli --test serve`, `cargo test -p ferrobase-backup --features test-support` — Expected: PASS. Then the last commands.

- [ ] **Step 5: Commit** with the security checks in the body (L3: no restore beside a server; L4: the old database moves aside, never deleted, and `secret.key` is not touched; L5: another key restores nothing; L6: no secret in any output; L7: an argument never becomes a path; the restore prints what a restore with another master key loses):

```bash
git add crates/ferrobase
git commit -m "ferrobase: the commands backup now, list, restore and new-key"
```

## Stage C: the end

### Task 12: The documents and the full suites

**Files:**
- Modify: `README.md` (a new section `## Backups` after `## Logs`: the kinds, the keys with an example `ferrobase.toml` for local and S3, `FERROBASE_BACKUP_KEY` and `ferrobase backup new-key` (keep the key apart: a lost key loses each S3 set), `ferrobase config secret set backup.s3.secretAccessKey` and the env name for a restore, the layout of a target and the pool, what a set holds and never holds (`secret.key`, `.env`, the log database), the pre-migration sets, `backup now|list|restore` with examples, a restore with `--replace`, the new database id, the master key at a restore, one target for one deployment, a bucket apart from the files bucket; `## Limits and flags` gets the bounds of rulings 6, 14, 15, 20; `## Restore a data directory: ferrobase data new-id` points to `backup restore`), `crates/ferrobase/tests/readme.rs` (`the_readme_has_a_backups_section`: each key of `BackupSettings::KEYS`, `FERROBASE_BACKUP_KEY`, `backup restore`, `new-key`, `pre-migration`), `docs/specs/2026-12-12-services-1e-design.md` (status: 1e-6 built, with its plan and facts; a section "10.1 Changes made during the build" that lists, one line each, the rulings of this plan that changed or settled the text of section 10 and of section 14 (rulings 2 to 24; `aead-stream` 0.6.0 replaces the `stream` feature of `aead`, which does not exist; `rusqlite` feature `backup`), and the lines that the implementers of Tasks 1 to 11 report as "the build changed this"; section 14: the `aead` line corrected and an `aead-stream` line), `docs/specs/2026-11-30-ferrobase-design.md` (the 1e row of section 12 says "1e-1 to 1e-6 built" and names this plan). No change of `.github/workflows/ci.yml` is needed (final review, item 10): its `cargo test --workspace` step runs `ferrobase-backup`, whose dev-dependencies turn on the s3 and data test support, and its src has no `cfg(feature)` code

**Interfaces:**
- Consumes: each task.
- Produces: no new name.

Test rules: no sleep, no poll with a deadline, no upper bound on time, no random input; `HANG_GUARD` only on a failure path.

- [ ] **Step 1: Write the failing README test** in `readme.rs`, run `cargo test -p ferrobase --test readme` — Expected: FAIL on the assertion. Write the README text and the spec changes. Run again — Expected: PASS.

- [ ] **Step 2: The full suites, one time (the controller, on the Linux machine).** `cargo test --workspace` and `cargo test --workspace --features ferrobase-js/test-support,ferrobase/test-support,ferrobase-auth/test-support,ferrobase-config/test-support,ferrobase-mail/test-support,ferrobase-log/test-support,ferrobase-s3/test-support,ferrobase-backup/test-support`, `pnpm --dir client test`, `pnpm --dir client typecheck`, then the three clippy commands and `cargo fmt --all --check` of the Global Constraints. Each must pass. A failure is fixed at its root cause (Global Constraints).

- [ ] **Step 3: Commit:**

```bash
git add README.md crates docs .github
git commit -m "docs: the backups of part 1e-6"
```

## After the last task

Report to the owner: what is proved (the tests of each task), the seven items of "For the owner", and what is not proved: a backup to a real S3 service over HTTPS (the tests use the in-process server on a loopback address), the time of a copy of a large database under a real write load on the build machine (the tests drive the writes between steps), a set larger than the 512 MiB that the test S3 server keeps, a crash of the process in the middle of a set or a restore (the tests cut a run by a fault, a stop or a cancel, not by a kill of the process; ruling 9 and ruling 18 hold it by construction), and the restore of a Yjs part (no part is registered yet).

## Self-review record

- Spec coverage (section 10): the online backup API from a connection of its own, steps of 1 000 pages, `integrity_check` (Task 2: C1 to C6); a set as a directory or a prefix with `manifest.json` (format 1 with the binary version, schema version, database id, time, kind, SHA-256 of each part) and `db.sqlite`, blobs of `_files` and the parts (Task 3: M1, W1; Task 5: E1); one pool `blobs/`, each set lists its hashes, a set copies only the blobs that the pool lacks (Task 3: W2; Task 5: E2; Task 10: S2); `BackupParts::register(name, source)` (Task 3: M4, W1); the log database is not in a set (Task 3: W5); `pre-migration` before a pending migration in `<data>/backups/pre-migration/`, keep 3 (Task 9: P2, P3); `scheduled` by `backup.schedule` (cron of 3b, UTC), with blobs and parts, to `backup.target` (local with `backup.dir`, or S3 with `backup.s3.*`), keep `backup.keep` default 7 (Task 8: G1, G2; Task 10: S1, S4); `manual` with `ferrobase backup now` (Task 11: L1, L2); never `secret.key` or `.env` (Task 3: W5); S3 sets encrypted with XChaCha20-Poly1305 STREAM, 64 KiB chunks, the key from `FERROBASE_BACKUP_KEY` (base64url of 32 bytes) (Task 1: K1 to K5; Task 5: E1, E3); local sets not encrypted (Task 3: W1); the manifest holds the check value (Task 5: E1); restore with no server, each hash checked, database and blobs in place, `replace_database_id`, the master key text (Task 7: R1 to R8, KF1; Task 11: L1, L3, L4). The tests of the spec: a backup while writes run (C2, C3), a changed byte fails the restore (R2), a scheduled set copies only new blobs (S2), the pre-migration set exists before the first statement (P2, P4), a restore gives a new database id (R1), an S3 set does not open with another key (E3, R3, L5). Section 14: `rusqlite` feature `backup` (Task 2); `aead` STREAM through `aead-stream` (Task 1, ruling 2).
- The rules of the brief: bounded requests with deadlines and no proxy, redirect or secret leak (Task 4: O5, O6; Task 5: E5); no secret in logs, errors, `Debug`, Sentry (K4, E5, G4, G5, S6, L6); a set counts only after `integrity_check` and all hashes (Task 2: C6; Task 3: W4; ruling 9); a restore checks every hash before it replaces anything, never deletes live data, switches the database last and resumes (R2, R4, R6); streamed encryption in 64 KiB chunks (K1); bounded disk and the shared pool (N1, N2, N5); bounded concurrency (S3; ruling 20); known-breakable tests in each "Run" step; no real time waits (TestClock, held steps, counting pacer); private tempdirs; scoped log captures; the pre-migration set under the lock before the first migration statement (P2, P4, P5).
- Names: the table "Names that the tasks share" was checked against each Interfaces block: `BackupKey::{parse, generate, check_value, check_hex}`, `seal_file`, `open_file`, `SealWriter`, `SealReader`, `copy_database(&Connection, &Path, &AtomicBool, &dyn Pacer, Option<&dyn CopyHooks>)`, `open_source(&Path)`, `Manifest::{to_bytes, parse, part}`, `SetId::{new, parse, as_str, kind}`, `BackupParts::register`, `Target`, `LocalTarget::{open, write_db_only_set_blocking, prune_blocking, open_read_only}`, `write_set(&dyn Target, SetSource, &Arc<AtomicBool>)`, `S3Blobs::{put_named, open_named, exists_named, delete_named, list}`, `S3Target::{new, probe}`, `prune(&dyn Target, usize, Option<&SetId>, Option<&BackupKey>)`, `read_sealed_manifest`, `restore(RestoreArgs)`, `key_fits(&Path, &EnvValues, &Path)`, `BackupSettings::{KEYS, resolve, cron}`, `backup_key`, `EnvS3Secret::of`, `s3_keys_of`, `AuthS3Secret::of(auth, key)`, `PreMigration`, `ExtraOps`, `Auth::set_extra_ops`, `BackupService::{open, run_now, list, runs}`, `start_schedule`, `BackupGuard::end`, `backup_parts`, `backup_command::run`.
- The Review Focus lines each have a test: W4/N3/N4/S5; R2/R3/R4/R5/E3; C2/C3/W3; N2/N5/N6; K4/E5/G4/L6.
