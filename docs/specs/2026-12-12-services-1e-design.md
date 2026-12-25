# Data core, part 1e: other services: design

Date: 2026-12-12
Status: design. Sub-part 1e-1 (configuration and secrets) is built (see section 5.8, "Changes made during the build"). Sub-part 1e-2 (files) is built (see section 6.5). Sub-part 1e-3 (email) is built (see section 7.1). Sub-part 1e-4 (log delivery) is built (see section 8.1). Sub-part 1e-5 (S3 and thumbnails) is built (see section 9.1). Sub-part 1e-6 (backups) is built (see section 10.1). Sub-part 1e-7 (push) is built (see section 11.1.1). Sub-part 1e-8 (TLS) is built (see section 11.3). The plan of sub-part 1e-8 is `docs/plans/2026-12-14-services-1e-tls.md`, with its facts in `docs/plans/2026-12-14-services-1e-tls-facts.md`. The plan of sub-part 1e-7 is `docs/plans/2026-12-14-services-1e-push.md`, with its facts in `docs/plans/2026-12-14-services-1e-push-facts.md`. The plan of sub-part 1e-6 is `docs/plans/2026-12-14-services-1e-backups.md`, with its facts in `docs/plans/2026-12-14-services-1e-backups-facts.md`. The plan of sub-part 1e-5 is `docs/plans/2026-12-14-services-1e-s3.md`, with its facts in `docs/plans/2026-12-14-services-1e-s3-facts.md`. The plan of sub-part 1e-4 is `docs/plans/2026-12-14-services-1e-logs.md`, with its facts in `docs/plans/2026-12-14-services-1e-logs-facts.md`. The plan of sub-part 1e-3 is `docs/plans/2026-12-13-services-1e-email.md`, with its facts in `docs/plans/2026-12-13-services-1e-email-facts.md`. The plan of sub-part 1e-1 is `docs/plans/2026-12-12-services-1e-config.md`, with its facts in `docs/plans/2026-12-12-services-1e-config-facts.md`. The plan of sub-part 1e-2 is `docs/plans/2026-12-13-services-1e-files.md`, with its facts in `docs/plans/2026-12-13-services-1e-files-facts.md`.
Parent: `docs/specs/2026-11-30-ferrobase-design.md`, section 4 ("Other services"), section 6 ("Logging, debugging, and tests"), section 10 ("Operations") and the 1e row of section 12. Builds on part 1a, part 1c (`docs/specs/2026-12-10-auth-1c-design.md`: the `Mailer`, the master key, the HKDF labels, the private `_` tables, the settings reader, the control socket), part 3a (`docs/specs/2026-12-06-js-runtime-3-design.md`: jobs, `log`, the settings of section 13) and part 3b (`docs/plans/2026-12-12-js-runtime-3b.md`, rulings 29 and 33).

The owner was away when this spec was written and asked for the design to be decided. Each decision is a ruling in section 12, with its reason and its cost. Section 13 lists the decisions that are hard to reverse. The owner can veto each ruling.

## 1. Goal

A deployment of Ferrobase sends mail, keeps files, sends push notifications, makes backups, gets its own TLS certificates, and delivers its logs, with no other service than an SMTP server, an optional S3 store, and the push services of Apple and Google. An operator sets the deployment in one configuration file and the environment. The credentials of these services are in the database, sealed with the master key.

## 2. Not in part 1e

| Item | Where it goes |
|---|---|
| Jobs, retries, cron | Part 3a (jobs) and part 3b (cron) |
| A JS API for app secrets (`secrets.get` in server code) | Sub-project 4 (secrets for each package). 1e-1 kept the names `app.*` free for it. The names `app.*` are released: packages use `pkg.<package>.<key>` (spec 4, ruling 15) |
| The admin API and its pages for files, backups, logs, push devices | Sub-project 7. 1e gives CLI commands and control-socket ops |
| A native module that gets a push token on the phone | The app. 1e gives the route that takes a token, and a client helper |
| Image transforms other than thumbnails (crop by hand, filters, formats) | Sub-project 6 (images) |
| Inbound mail (IMAP, SMTP listener) | A package of sub-project 3c. 1e-8 gives it certificates |
| A restore while the server runs | Later. 1e-6 restores to a stopped data directory |
| Encryption of the database file at rest | Not in the design. The secrets in it are sealed (part 1c) |
| The zero-downtime restart | Sub-project 7 |

## 3. Terms

| Term | Meaning |
|---|---|
| Key | The dotted name of one setting, such as `mail.smtp.host`. One key has one meaning in each source |
| Source | A place that gives a value to a key: a flag, the process env, the `.env` file, the configuration file, `package.json`, the database (secrets only), or the default |
| Configuration file | The TOML file of a deployment (`ferrobase.toml`) |
| Secret key | A key whose value is a credential. It never comes from a flag, the configuration file or `package.json` |
| Blob | The bytes of one file, named by their SHA-256 |
| File | One row of `_files`: a blob with a name, a type and an owner. A record field holds the id of a file |
| Store | The place of blobs: the local disk or an S3 bucket |
| Backup set | One backup: a database copy, a manifest, and (for a scheduled backup) the blobs and the Yjs data |

## 4. The sub-parts

Each sub-part has its own plan, ships alone, and leaves a server that builds and passes its tests. The order follows the dependencies.

| # | Sub-part | Contents | Depends on |
|---|---|---|---|
| 1e-1 | Configuration and secrets | The configuration file, one registry of keys for each setting of `serve`, the existing flags as names of keys, the table `_secrets`, `ferrobase config` | 1c |
| 1e-2 | Files | The `file` field type, content-addressed blobs on the local disk, upload and download, signed URLs, the `files` primitive of server code | 1e-1; 3b for the primitive |
| 1e-3 | Email | SMTP through `lettre` behind the `Mailer` of 1c, templates, the `mail` primitive of server code | 1e-1; 3a |
| 1e-4 | Log delivery | The log database, the Sentry layer, the start of the subscriber after the settings | 1e-1 |
| 1e-5 | S3 and thumbnails | The store trait with an S3 implementation, thumbnails of images | 1e-2 |
| 1e-6 | Backups | The online backup to disk or S3, the backup before a migration, scheduled backups with blobs and Yjs data, restore | 1e-5; 3b (cron) |
| 1e-7 | Push | The table `_push_devices`, APNs and FCM, the `push` primitive, the capture transport | 1e-1; 3a |
| 1e-8 | TLS | The HTTPS listener of `serve`, ACME (TLS-ALPN-01 and HTTP-01), certificates for listeners | 1e-1 |

Files go before email because part 3b waits for them (3b ruling 29). Log delivery comes before backups and push because their failures must reach Sentry.

## 5. Sub-part 1e-1: configuration and secrets

### 5.1 Contents

- A new crate, `ferrobase-config`. It reads the configuration file, keeps the registry of keys, and gives each key its value and its source. It holds no setting of its own and depends on no other crate of the workspace.
- Each setting of `serve` that an operator sets for a deployment becomes a key: the 44 keys of 1c (`http.*`, `auth.*`), the 25 limits of server code (`serverCode.*`), the sync limits (`sync.*`), the retention (`retention.*`), the WAL ceiling (`storage.walCeilingMb`), and `http.port`, `http.sourceMaps`, `http.allowOrigin`. Each existing flag stays, as a name of its key.
- These stay flags only: `--app`, `--data`, `--prebuilt`, `--prebuilt-native`, `--native`, `--native-channel`, `--env-file`, `--config`, `--set`, `--allow-acl`, `--log-format`, and the hidden test flags. They name a run or a path, or they override a check, so a file must not hold them.
- The table `_secrets` holds the secret keys of the services, sealed with the master key.
- `ferrobase config show` prints each key, its value and its source; a secret key shows only its source. `ferrobase config secret set|list|remove` changes the secrets, through the control socket when a server runs, else directly (the rule of 1c section 26.1).
- `ferrobase dev` reads no configuration file: a dev run comes from the app and the flags only.

### 5.2 Sources and their order

A key gets its value from the first source that has it:

1. a flag (a named flag, or `--set <key>=<value>`);
2. the process env;
3. the `.env` file (1c section 24.1, with its rules);
4. the configuration file;
5. the app's `package.json`, key `"ferrobase"` (only the keys that 1c lets come from it: the app settings, never a deployment value);
6. for a secret key only: the row of `_secrets`;
7. the default.

- A secret key comes only from 2, 3 or 6. A secret key in a flag, in the configuration file or in `package.json` stops the start, with a message that names the key, the env name and `ferrobase config secret set`.
- The env name of a key is the 1c form: `FERROBASE_` and the parts in capitals with `_` between and `_` before each capital of a camel-case part (`serverCode.writeRuntimes` is `FERROBASE_SERVER_CODE_WRITE_RUNTIMES`).
- A section is the first part of a key (`http`, `auth`, `serverCode`, `sync`, `retention`, `storage`; later `files`, `mail`, `log`, `backup`, `push`, `tls`). An env name that starts with the env prefix of a section and names no key stops the start. Other `FERROBASE_` names (`FERROBASE_SECRET_KEY`, `FERROBASE_PUBLIC_*` of the build, the test names) are not read by the registry.
- A value changes at a restart. A secret changes at once (section 5.5).

### 5.3 The configuration file

- The path is `--config <path>`, else `<data>/ferrobase.toml` when it exists. With no file, the source is empty. A `--config` path that does not exist stops the start.
- TOML 1.1 (`toml` 1.2.3 reads TOML 1.1; for example, an inline table can span lines). A table is a section; a dotted key is a key: `[serverCode] writeRuntimes = 4` and `serverCode.writeRuntimes = 4` are the same. Key names are the camel-case names of the registry.
- A value has the TOML type of its key: an integer, a boolean, a string, or an array of strings. A string is also accepted for an integer key, as in the env.
- A key whose value is JSON in the env (`http.csp`) is one TOML string that holds the same JSON. A TOML table below such a key (`[http.csp]`) is refused, with a message that names the key and says "give it as one JSON string" (ruling 36).
- An unknown key, a wrong type and a secret key stop the start, with the path of the file and the key.
- The file holds no secret, so its mode is not 0600. But another user must not change it: it can name a trusted proxy or an SMTP host. A file that another user owns (except root), or that the group or others can write, stops the start. A link is followed one time; a link to a link is refused. The target is opened with no wait (a FIFO cannot hold the start), and the checks are made on the open file, which must be a regular file. Messages name the path as it was given, not the path of the target.
- At most 1 MiB. A file over the limit stops the start.

### 5.4 The registry

```rust
pub enum Place { Start, Deployment, Secret }          // Start: also package.json; Deployment: never package.json
pub struct KeySpec { pub key: &'static str, pub place: Place, pub repeat: bool }
pub struct Registry { /* sections and keys */ }
impl Registry {
    pub fn new(keys: impl IntoIterator<Item = KeySpec>) -> Result<Registry, ConfigError>;   // one key once
    pub fn allow_env_family(&mut self, prefix: &'static str, suffix: &'static str);       // the provider secrets of 1c
    pub fn env_name(key: &str) -> String;
}
pub struct Layers { pub flags: Vec<(String, String)>, pub env: EnvValues, pub file: Option<ConfigFile>, pub package_json: serde_json::Value }
impl Layers {
    pub fn check(&self, registry: &Registry) -> Result<(), ConfigError>;          // unknown keys and names, secrets in a wrong source
    pub fn raw(&self, registry: &Registry, key: &str) -> Option<(Raw, Source)>;   // sources 1 to 5; None for a secret key
    pub fn secret_source(&self, registry: &Registry, key: &str) -> Option<Source>; // the env source of a secret key, no value
}
```

- Each part of the server declares its keys in a `&'static [KeySpec]`: `AuthSettings::KEYS` (1c), `ServerCodeSettings::KEYS`, `SyncSettings::KEYS`, and in later sub-parts `FileSettings::KEYS` and the others. The binary builds one `Registry` from all of them. Two parts that declare one key stop the start.
- The typed parse of a value stays with the part that owns the key. The registry gives the raw value and its source; the part gives a message that names the key and the source.
- `EnvValues` and `EnvSource` move from `ferrobase_auth::secrets` to `ferrobase-config`; the auth crate exports them again under the old path.

### 5.5 Secrets

**Table.**

| Table | Columns | Keys |
|---|---|---|
| `_secrets` | `key` (text: a registered secret key), `value` (blob: sealed), `updated_at`, `updated_by` (`cli` for each CLI actor, or a user id) | PK `key` |

- The auth crate makes it with its other private tables (`ferrobase_auth::schema::install`), and it is in `PRIVATE_TABLES`: the guard of 1c section 5.5 denies each read and write of it outside the auth scope, so server code and rules never read it.
- A value is sealed with XChaCha20-Poly1305 and the sub-key of the new HKDF label `ferrobase/1/wrap/config-secret`. The associated data is the table name and the key, so a value cannot move to another key.
- `_secrets` is in `WRAPPED` (a master key rotation seals each value again) and in `KEYED_TABLES` (a data directory whose database has a secret does not get a new random master key, and `reset-secrets` deletes the rows and names the keys that it deleted).
- Each write binds the master key (the `_meta('auth_key_check')` value of 1c), in its own transaction.
- An event `secret.set` or `secret.removed` in `_auth_events`, with the key and the actor, never the value.

**Service.**

```rust
pub struct Secrets { /* in ferrobase-auth */ }
impl Secrets {
    pub fn get(&self, key: &str) -> AuthResult<Option<(Zeroizing<String>, SecretSource)>>;   // env, then .env, then _secrets
    pub fn set(&self, actor: &Actor, key: &str, value: Zeroizing<String>) -> AuthResult<()>;
    pub fn remove(&self, actor: &Actor, key: &str) -> AuthResult<bool>;
    pub fn list(&self) -> AuthResult<Vec<SecretView>>;                                       // key, source, updated_at, updated_by; no value
    pub fn changes(&self) -> tokio::sync::watch::Receiver<u64>;                              // +1 at each set and remove
}
```

- A key that is not a registered secret key is `invalid_request`: a typo does not store a value that nothing reads.
- A value is 1 to 65 536 bytes of UTF-8 text with no NUL.
- A secret from the env wins over the stored one, as for a provider client secret of 1c. `list` says when the env hides a stored value.
- A service that holds a client (SMTP, S3, APNs, FCM, Sentry) watches `changes()` and makes its client again with the new value. So `secret set` through the socket has effect with no restart.
- No log line, no span and no answer holds a value. `Debug` of each type that holds a value prints the key only.

**Control-socket ops and CLI.**

| Op | Args | Result |
|---|---|---|
| `secret.set` | `{key, value}` | `{key, source: "database", hiddenBy: null or "env" or ".env"}` |
| `secret.remove` | `{key}` | `{removed}` |
| `secret.list` | | `{secrets: [{key, source, updatedAt, updatedBy, hiddenBy}]}` |

`ferrobase config secret set <key> (--value-stdin | --value-file <path>)`, `ferrobase config secret remove <key>`, `ferrobase config secret list`, each with `--data`, `--json`, `--config`, `--env-file`, and, for the direct path with no server, `--public-url` and `--app` (the direct path loads the settings of auth, which need the public URL; ruling 37). A value never comes from an argument. The CLI scrubs `value` from the request line as it scrubs `password` (1c).

- **Reads change nothing (ruling 38).** `config show` and `config secret list` on the direct path make no file and no directory: they do not secure the data directory, load or make a master key, run migrations or call `install`. `secret list` opens `<data>/db` with a read-only connection (`query_only`) and reads the keys and times of `_secrets`, never a value. A missing database or table is an empty list.
- In the JSON of the ops, a source is `"env"`, `".env"` or `"database"`.
- Each value of a secret key reaches code only through `Secrets::get`. The layers of section 5.4 give no value of a secret key, only its source.

### 5.6 Security rules

- A secret is in memory only in `Zeroizing` types.
- The configuration file is refused when another user can change it (section 5.3).
- No new HTTP route in 1e-1.
- The authority of the control socket is the authority of 1c (the data directory).

### 5.7 Tests that matter

| Property | Test | It fails when |
|---|---|---|
| The order of the sources | `sources_in_order`: one key with a value in each of the 5 sources; each removal of the first source shows the next | One source is read in the wrong place |
| A secret is refused in a wrong source | `secret_in_wrong_source`: a secret key in a flag, the file and `package.json`; each stops the load and names the key | A credential can be in a file that is not private |
| The file is checked | `config_file_rules`: a file that the group can write, of another owner, over 1 MiB, with an unknown key, with a wrong type: each stops the load with the path | A file that another user changes is read |
| An unknown env name stops the start | `unknown_env_name`: `FERROBASE_SERVER_CODE_WRITE_RUNTIME` (a typo) stops it; `FERROBASE_PUBLIC_X` does not | A typo in a deployment is silent |
| A secret is sealed | `secret_is_sealed`: after `set`, the row's bytes do not hold the value; a copy of the row to another key does not open | A value is stored in clear, or can move |
| Server code cannot read secrets | `raw_sql_cannot_read_secrets`: a raw read of `_secrets` outside the auth scope is refused by the guard | The table is not in the guard |
| A rotation keeps secrets | `rotate_master_key_keeps_secrets` | `_secrets` is not in `WRAPPED` |
| A reset removes them | `reset_secrets_deletes_secrets` and `a_database_with_only_secrets_keeps_its_key` | `_secrets` is not in `KEYED_TABLES` |
| A change reaches a watcher | `secret_change_is_seen`: a watcher gets a new generation after `set` through the socket | Services keep an old credential |
| No value in a log | `secret_values_never_logged`: the log lines of a set, a get and a failure hold no value | A log leaks a credential |

### 5.8 Changes made during the build

Sub-part 1e-1 is built. The build changed these points of the text above.

- **`Secrets` signatures.** Each method that reads or writes the database takes the `&Auth` of the server: `get(&self, auth, key)`, `set(&self, auth, actor, key, value)` (it gives the `SecretView` of the stored row, not `()`), `remove(&self, auth, actor, key)`, `list(&self, auth)`. `changes()` takes no argument. The watch channel holds a generation number (`u64`), not a value, so it holds no secret.
- **`updated_by`.** The column holds `cli` for each CLI actor (the event detail of a CLI actor also has the `uid` of the process). It holds a user id for a user actor.
- **Env hides a stored value.** An env value with no text counts as set, as for a provider secret of 1c, and it hides the stored value. `SecretView` has the field `empty`, and `hiddenBy` names the source that hides the stored value. With no server running, `hiddenBy` comes from the environment of the command, which can differ from the environment of the server.
- **Stale rows.** `list` also shows a stored row whose key is no longer a secret key of the server, marked `unknown` with no value. `remove` accepts such a key only when a row exists. `reset-secrets` still deletes each row and names the keys.
- **`remove`.** A `remove` of a key with no row gives `{"removed": false}` and writes no event.
- **Control socket line.** The limit of one request line is `6 * 65 536 + 4096` bytes, so that a value of 65 536 bytes of control characters (escaped in JSON) fits.
- **Reads on the direct path.** `list` with no server opens the database read-only and immutable. When a `-wal` file exists, it reads the frames with a connection that does no checkpoint at close. It makes no file. It takes no lock, with one exception: a `-wal` file with no `-shm` file (a crash left them and no server runs). SQLite can read the frames of a WAL without a shared-memory file only with the index in memory, which needs an exclusive lock on the database for the time of the read. A server that starts in those milliseconds can get `SQLITE_BUSY` at its first read. A copy of the database would avoid the lock, and costs the size of the database. A `set` or `remove` on a data directory that does not exist is refused before anything is made. `config show` notes on stderr that `--data` does not exist (exit 0).
- **Stored secrets in `config show`.** `config show` reads the stored secrets through `secret.list` (the socket when a server runs, else the offline read). For each key it prints `the database (set <time> by <actor>)` (UTC, RFC 3339), the env source, or `not set`, and marks a stored value that an env value hides. When the list cannot be read, it prints the other keys and ends with exit 1 and the error.
- **Hidden flag.** `--ota-allow-plain-js` is a hidden test flag, so it stays a flag only (section 5.1).
- **Test binary.** `ferrobase-test` has a `config` command with the registry of the test keys. Its only secret key is `probe.secret` (the section `probe`); the shipped binary has no secret key until 1e-3. Its tests need the feature `test-support`.
- **Key given two times (ruling 40).** The refusal applies to each flag of `serve` and of server code, also for a key that repeats (a dropped `--set` value is worse than a refusal). The flags of auth (`--trusted-proxy` with `--set http.trustedProxy`) are not refused: both values of a repeat key are kept.
- **`dev`.** `ferrobase dev` reads no configuration file and refuses `--set` of a key that `serve` has and `dev` has not (ruling 12).
- **Secret refusal.** A secret key in a flag, in `--set` or in the file stops the start with the message of 1c (the key, the env name and `ferrobase config secret set`), before the other checks (also a registry secret key in the file, before an unknown key that sorts first).
- **Names that are not keys.** A text that is not of the form of a key (a secret that was typed in its place) is never printed: the messages of the file reader, of the layers and of `config secret set|remove` say "a name that is not of the form of a key".
- **Env names of `dev`.** `ferrobase dev` ignores the env names of the keys of `serve` that it does not read (a shell that is set up for `serve`). A name of a section that is no key at all still stops it.
- **Types in the file.** A boolean or an integer for a text key is read as its text (`auth.issuerName = true` is `"true"`); a finite float is read as its text with its decimal point kept (`0.25`, `8080.0`; ruling 14 of the 1e-4 plan), so each key's own parse decides (an integer key refuses `8080.0`, `log.sentry.sampleRate` reads `0.25`); a NaN, an infinity, a date and an array of other than strings are refused.
- **One read.** `serve` reads the layers one time at start and passes them to auth, so a change of a file between two reads cannot split the versions.
- **Events.** `secret.set` and `secret.removed` joined the event list of 1c section 23.
- **Keys of 3b.** Part 3b is merged into this branch, and the 3b keys are added: `serverCode.migrationStepLimitMs`, `routes.calls`, `routes.waitMs`, `routes.bodyLimitMb`, `routes.streamLimitMb`, `routes.streamLimitMs`, `fetch.allowCidr` (repeat), `fetch.calls` and `fetch.connections` (each a deployment key; ruling 14). The test `s7_each_flag_of_server_code_is_a_key` of `serve_settings.rs`, which ties the flags of server code to the key list, turned red at that merge, and is green with the keys. The counts changed: `serverCode.` is 26 in `s3_the_registry_holds_each_flag_of_serve_once`, and the line count of `x1_show_prints_each_key_with_its_source` in `config_cli.rs` is 87.

## 6. Sub-part 1e-2: files

### 6.1 Contents

- A field type `file` in the schema (`file()` in `@ferrobase/client/schema`, with the options `public`, `maxBytes`, `types` (a list of MIME types), and `thumbs` for 1e-5). The value is a file id or null. The compiled schema gets the type, so `FORMAT_VERSION` goes up by one. A list of files is a relation to a collection with a `file` field; there is no list type.
- Blobs are content-addressed and immutable: `<data>/files/sha256/<2 hex>/<2 hex>/<64 hex>`. A blob is written to a temporary file in the same directory, synced, and renamed. Two uploads of the same bytes keep one blob.
- Upload: `POST /api/files` with a bearer and the body as a stream (no multipart). Headers: `Content-Type`, `X-File-Name` (percent-encoded). The server hashes while it writes, checks `files.maxUploadMb` (default 100), sniffs the type of the first bytes (`infer`), and makes a row of `_files` owned by the caller, with no record yet. The answer is `{id, size, type, name}`.
- Attach: a record write that sets a `file` field checks, in its transaction, that the file exists, that its owner is the writer (or that server code writes), that it is not attached to another record field, and that it fits `maxBytes` and `types`. Then the row of `_file_refs` is written. A write that changes or clears the field, and a delete of the record, remove the reference in the same transaction.
- Download: `GET /api/files/<id>` with a bearer: the server reads the record of the reference with the rules of the caller (the row rule and the field read rule). `GET /api/files/<id>?exp=<ms>&sig=<mac>`: a signed URL, with no bearer, for `<img src>`. `POST /api/files/sign` with a list of ids gives signed URLs for the files that the caller can read, with a life of `files.urlMinutes` (default 60). A file of a `public` field has a URL with no signature.
- A signed URL holds the file id and the time of its end. The MAC is HMAC-SHA-256 with the sub-key `ferrobase/1/sign/file-url` (reserved by 1c), over the id and the end time.
- Range requests, `ETag` (the hash) and `Cache-Control: private, max-age=<rest of the URL's life>` (public: `public, max-age=31536000, immutable`).
- The trim: a file with no reference and older than `files.unattachedHours` (default 24) is deleted; a blob that no row names is deleted after it. A file whose record is deleted loses its row at once and its blob at the next trim.
- Server code (needs 3b): `files.put(body, {name, type})` gives a file row owned by the server; `files.get(id)` gives a `ReadableStream` and the row; `files.url(id, {minutes})`; `files.delete(id)` for a file with no reference.

### 6.2 Tables

| Table | Columns | Keys |
|---|---|---|
| `_files` | `id` (ULID), `hash` (64 hex), `size`, `type`, `name`, `owner` (user id or null for server code), `public` (0 or 1, from the field at attach), `created_at`, `attached_at` (null) | PK `id`; index `hash`; index `(attached_at, created_at)` |
| `_file_refs` | `file`, `collection`, `record`, `field` | PK `file`; unique `(collection, record, field)` |

Both are private tables of the data core (not of auth), outside the change capture. A client sees a file only through the field value of a record.

### 6.3 Security rules

- A download sends `X-Content-Type-Options: nosniff`, `Content-Security-Policy: sandbox; default-src 'none'`, and `Content-Disposition: attachment` for each type that is not in a fixed list of safe inline types (images other than SVG, PDF, audio, video, plain text). HTML and SVG are always attachments.
- A path is built only from the 64 hex characters of a hash.
- An upload holds a slot of `files.uploads` (default 8 at one time for each user, 64 in all). The answer of a full set is 429.
- A file id that the caller cannot read is `not_found`, the same answer as an id that does not exist.
- The MAC compare is constant-time (`mac_eq` of 3b ruling 37).

### 6.4 Tests that matter

A blob written once for two uploads; a crash between the write and the rename leaves no row; a file of another user cannot be attached; a read rule that hides the record hides the file; a hidden field hides the file; a signed URL after its end, with a changed id, or with a changed end, is refused; an HTML upload is served as an attachment with the sandbox header; an upload over the limit with no `Content-Length` is cut at the limit with 413; the trim deletes an unattached file and keeps an attached one; a range request.

### 6.5 Changes made during the build

Sub-part 1e-2 is built. The build changed or settled these points of the text above.

- **Thumbnails.** The field keeps `thumbs` (at most 4 texts `<w>x<h>`, each 0 to 2048). Nothing serves a thumbnail until 1e-5. The format goes up one time, to 6.
- **The field.** The compiled field always has the keys `public`, `maxBytes`, `types` and `thumbs`. An entry of `types` is a lower-case `type/subtype` or `type/*`. The column is `TEXT` with the check `length(<column>) = 26`. A `file` field has no default, cannot be expanded, cannot be a key field and cannot be searched.
- **The settle.** A file that leaves its last place loses its rows at each commit. The commit step reads the change capture, so a cascade, a set-null action, a hook, a transaction and raw SQL all free the file. A raw write can clear a `file` field and cannot set one: the commit fails. A clear frees the file as a delete does.
- **The limits of a field.** `maxBytes` and `types` bind each writer, server code too. The owner check applies to a user only. One refusal (`invalid_row`) covers "no file", "a file of another user" and "a file that is attached".
- **A third table.** The tables are `_files`, `_file_refs` and `_file_trash`. The trash holds the hash of each deleted row. A sweep deletes a blob only when no row names its hash and no upload of it runs. One sweep runs at a time.
- **Upload path.** The server writes an upload to `<data>/files/tmp/`, not to the directory of the blob, because the hash is known only at the end. It syncs the directory after the rename and empties `tmp/` at the start.
- **Stored type and download.** The stored type is the type that `infer` finds, else the type of the client, else `application/octet-stream`. A claim with `*` is refused. An inline download is only for `image/*` other than SVG, PDF, audio, video and plain text. Other types, HTML, SVG and XML included, are attachments.
- **Signed URL.** The URL is absolute: `<origin>/api/files/<id>?exp=<ms>&sig=<mac>`. The `sig` is base64url of the 32-byte MAC over the id and the `exp` text. The server checks it before it reads the database. An end that is past gives `403 url_expired`; each other fault gives `403 invalid_signature`. A signed URL has `max-age` of one year at most.
- **A public field.** The URL of a file in a `public` field is plain, with no `exp` and no `sig`, also when a caller gives minutes. The `public` mark follows the field after each start sweep.
- **Sign.** `POST /api/files/sign` takes `{"ids": [...]}` (1 to 100 ids) and the scope `read`. It answers `{urls, expiresAt}` and leaves out each id that the caller cannot read. The body is at most 16 KiB and the read has a total limit of 30 seconds.
- **Upload answers.** The answer is 200 with `{id, size, type, name}`. Over the limit is `413 too_large` with `limit`. A full set of slots is `429 too_many_uploads` with `Retry-After: 1`. 30 seconds with no data is `408 upload_idle`. A body that ends early is `400 upload_cut`. An upload needs the scope `write`.
- **Impersonation.** An impersonation session cannot upload (`403 not_allowed`), because the mark needs a stored column. The attach of an existing file is a record write and carries the mark.
- **Keys.** The spec's `files.uploads` is two keys: `files.uploads` (default 64, 1 to 4 096) and `files.uploadsPerUser` (default the smaller of 8 and `files.uploads`). The other keys are `files.maxUploadMb` (100, 1 to 102 400), `files.urlMinutes` (60, 1 to 10 080) and `files.unattachedHours` (24, 1 to 8 760). Each is a deployment key with no flag. `dev` uses the defaults. The slots of `files.uploads` are shared with `files.put`. No minimum upload rate applies.
- **The trim.** It runs each hour. At the start, after the migrations, the server sweeps the references (a reference whose record no longer holds the file goes, and so does a replace mark that no commit settled) and then the blobs.
- **A rename keeps the files.** A migration that renames a `file` field or its collection moves the references in its own transaction. The migration file says so in a line of its section, `-- This step moves the files of: <collection>.<field> to <collection>.<field>`, which `migrate generate` writes and the runner runs after the SQL of the section, with bound values. A hand-written migration may carry the same line.
- **A drop frees the files.** A migration that drops a `file` field or its collection (`--allow-drop`), or casts the field to another type, frees its files in its own transaction: `-- This step frees the files of: <collection>.<field>`. The down of a migration that added a `file` field frees its files the same way.
- **The checks of a step line.** The runner checks each file step before it runs, against the tables that the SQL of the section left. Each collection of the step is of the package of the migration file. A free names a field that is no longer a `file` column (dropped, or cast to another type). A move goes from a field that is no longer a `file` column to one that is. A step that fails a check fails the migration, which rolls back, and the error names the line. `parse` refuses a line that is nearly a step (indented, another case, other spaces) and a step between the lines of a statement.
- **The origin of a free port.** `ferrobase test-server` listens on a free port and has no public URL of its own: once its listener is bound, the URLs of its files (`sign`, `files.url`) start with `http://127.0.0.1:<port>`. `ferrobase dev` binds its listener before the backend starts, so its URLs have the bound port also with `--port 0`; `--public-url` wins there.
- **Stop order of `serve`.** At a stop, `serve` ends the trim task before the control socket stops, and drops its hold of the files service before the database closes: the order of `dev`.
- **The sweep never frees for an unknown name.** A reference whose collection or field the schema does not name as a `file` field stays at the start sweep, with a `warn` log line that names the collection and the field: the sweep cannot tell a rename from a drop.
- **Server code.** `files.put`, `files.get`, `files.url` and `files.delete` are side requests with full authority. Each is `unavailable_here` at load, in a guard, in a hook, in a migration step and in a transaction. `files.put` answers `{id, size, type, name, createdAt}` and `files.get` answers `{file, body}` with `body` a `ReadableStream`. `files.url` takes 1 to 10 080 minutes. `files.delete` gives `conflict` for an attached file and `not_found` for no file.
- **Service place.** The `Files` service is in `ferrobase-data`, because the binary and the JS crate both use it. 1e-5 extracts the `BlobStore` trait, with the method names of `LocalBlobs` (`put`, `open`, `delete`, `exists`).
- **The blob store.** The blob store is for Unix only (it sets file modes: 0700 for directories, 0600 for blobs).
- **Known gaps.** A signed URL cannot be revoked before its end. A clock that goes back revives an expired URL. No test orders two sweeps and an upload at once (the one-sweep lock is correct by construction, and the refusal of a second mark is tested).

## 7. Sub-part 1e-3: email

- `SmtpMailer` implements the `Mailer` trait of 1c. The transport is chosen by `mail.transport`: `capture` (the 1c mailer, the default, with the warning of 1c) or `smtp`. `serve` with `capture` and a public URL that is not local writes the warning at each start.
- Keys: `mail.from` (required for `smtp`), `mail.replyTo`, `mail.smtp.host`, `mail.smtp.port` (default 587), `mail.smtp.security` (`starttls`, the default; `tls`; `none`, only for a host on a loopback address), `mail.smtp.username`, secret `mail.smtp.password`, `mail.smtp.timeoutSeconds` (default 30), `mail.smtp.pool` (default 2 connections).
- The 1c queue stays: two workers, 100 jobs, in memory. A mail of auth holds a live token, so it is never stored on disk. A lost mail costs the user a new request.
- `Mail` gets an optional `html` part. The texts of each `MailKind` are templates. The app can replace one with the files `mail/<kind>.txt` and `mail/<kind>.html` of the app directory, which the build checks.
- Templates use `minijinja` with HTML escape on for `.html`, no file loader, no `include`, and a fuel limit. The values of a template of auth are fixed (`link`, `token`, `code`, `issuer`, `user.name`, `minutes`).
- Server code (needs 3a): `mail.send({to, subject, text, html?, template?, data?, replyTo?})` sends one mail and gives the result. Retries are the job's: a call in a job that throws is tried again by 3a.
- No address, subject or text goes to a log line or to Sentry; the log line has the kind and the result code of the SMTP server.
- Tests: an SMTP sink in `test-support` (tokio, in the process, no container) that records each message; STARTTLS against the sink with the dev CA of 5e; a server that refuses with 5xx is one warning and `mail.failed`; a header injection in a name is refused by the builder; a template that loops is stopped by the fuel.

### 7.1 Changes made during the build

- **Crate.** A new crate `ferrobase-mail` holds the templates, the message builder, the SMTP sender and (feature `test-support`) the SMTP sink. It depends on no other crate of the workspace. `ferrobase-auth` uses it for the templates only. `ferrobase-js` does not use it: it has the trait `AppMail`, which the binary implements.
- **No pool of `lettre`.** The sender opens one connection for each mail and closes it inside its permit. The pool of `lettre` bounds idle connections only, so it could not bound the open sockets. `mail.smtp.pool` is the most connections open at one time. Server code gets at most `max(1, pool - 1)` of them, so the mail of auth always has one. The wait for a permit counts in `mail.smtp.timeoutSeconds`. The cost is one TLS handshake and one `AUTH` for each mail.
- **One owner.** Each backend has one `MailService`. It owns the capture file or the SMTP sender, and it serves both the mail of auth and `mail.send`. The direct path of the CLI (no server) keeps the capture mailer and the default templates.
- **Direct path.** `ferrobase auth` mail operations on a stopped server (`reset-mfa`, `invite --send-mail`, and the others) always write the mail to `captured-mail.jsonl` with the default templates, also with `mail.transport = smtp` and also when the app replaces a template. They do not send the mail.
- **Rate window.** The window of `mail.sendsPerMinute` is in memory. Each `serve` start and each restart of the `dev` backend begins a new window.
- **Auth addresses.** `names::email` in auth refuses with `invalid_email` each address that `parse_address` refuses (a non-ASCII local part, a label over 63 bytes), so one rule serves both. A user is never admitted with an address that the sender cannot reach.
- **`dev`.** `dev` always captures mail and never sends over SMTP. A change, a new file or a removed file in `mail/` restarts the dev backend. A `serve` reload on SIGHUP does not reload templates: a change of a template needs a restart.
- **Keys.** The keys are `mail.transport`, `mail.from`, `mail.replyTo`, `mail.smtp.host`, `mail.smtp.port`, `mail.smtp.security`, `mail.smtp.username`, the secret `mail.smtp.password`, `mail.smtp.timeoutSeconds` (1 to 300), `mail.smtp.pool` (1 to 64) and the new key `mail.sendsPerMinute` (default 60, 1 to 10 000). The default port is 465 for `tls`, else 587. Each key is a deployment value with no flag. A bad value stops the start.
- **Security.** `starttls` is required: the connection fails if the server does not offer STARTTLS. `tls` opens TLS first. `none` is accepted only for `localhost`, an IPv4 address in `127.0.0.0/8` or `::1`, with no DNS lookup. TLS is 1.2 or later, with the Mozilla roots and a check of the host name. No key names a private CA. `AUTH PLAIN` and `AUTH LOGIN` only.
- **Password.** The sender reads the password again when the secret changes, so a `secret set` has effect at the next send with no restart. `lettre` keeps its own copy of the password in memory, and this copy is not erased.
- **Addresses.** An address is ASCII only. An IDN domain is written as punycode. A name, a subject or an address with a line break, a zero-width character or a bidi control is refused by our own checks before `lettre` sees it.
- **EHLO and Message-ID.** `lettre` has no `hostname` feature. The EHLO name is the host of `http.publicUrl`. The Message-ID is 32 hex characters of 16 random bytes, and the domain of `mail.from`.
- **Templates.** The file of an app is `mail/<name>.txt` (required) and `mail/<name>.html` (optional). The first line of the `.txt` file is `Subject: …` and the second line is empty. A name is `[a-z][a-z0-9_-]{0,63}`. A file of more than 64 KiB, a file with CRLF line ends, a link, a directory, a file with another name, a `.html` file with no `.txt` file and more than 128 files stop the load. A file whose name starts with `.` or ends with `~` is skipped. `serve` and `build` load the templates first. A bad template stops `serve`, and `build` fails with `mail_template_invalid`. The build output holds no template.
- **Engine.** `minijinja` has no `serde` feature and no `multi_template` feature. An undefined name is an error (strict). Each render has a fuel of 50 000. The `.html` files escape HTML. The filter `safe`, `autoescape false` and a `javascript:` value in an `href` pass through, so escaping does not protect a URL. The app writes its templates and decides.
- **Values of auth.** The values are `issuer`, `link`, `token`, `code`, `minutes` and `user.name`, and for `impersonation_notice` also `actor` and `at`. A file that replaces a default is rendered with sample values at the load, so a name that the kind does not have stops the start.
- **Names in a mail.** The mail of `email_in_use` greets the holder of the address by the holder's own name, never the name of the user who asked. The mail of `email_change` to an unverified new address has no user name.
- **Capture file.** `Mail` has the optional parts `html` and `reply_to`. `MailKind` has the kind `app` for the mail of server code. The capture line leaves out an empty `html` and `reply_to`.
- **Capture warning.** `serve` with `capture` and a public URL that is not local writes one more warning at each start.
- **Failures.** A send that times out can still be delivered late. The server never retries it, and the queue of auth mail does not retry any mail. The error of a SMTP send has a fixed text and the code. A log line never holds an address of the mail, a subject, a text or a password. One exception: the reply text of a refused recipient. The server replaces each word that holds `@` in that text with `<address>`, so a reply that names an address with no `@` keeps that text.
- **`mail.send`.** It is a side request with full authority. It is `unavailable_here` at the load, in a guard, in a hook, in a migration step and in a transaction. The options are `to`, `cc` and `bcc` (each one address or a list; an address is a text or `{address, name}`; at least one `to`), `replyTo` (one address), `fromName`, `subject`, `text`, `html`, `template`, `data` (at most 64 KiB of JSON), `attachments` (a list of `{name, type, bytes}`; `bytes` is a view or an `ArrayBuffer`), `autoSubmitted` (`auto-generated`, the default, `auto-replied`, `auto-forwarded` or `no`) and `header` (one `{name, value}` header of the app: `X-…`, not `X-Ferrobase-…`, not a header that the server writes). Another option is `invalid_request`. The address of the From is always `mail.from`; `fromName` replaces only its name. A bcc address is only in the envelope. Each mail has `Auto-Submitted` and `X-Ferrobase-Origin: package/<name>`. The answer is `{transport, code, recipients, refused}`: `refused` holds the addresses that the SMTP server refused while it took the mail for the others, in request order. The keys `mail.maxRecipients` (50), `mail.maxAttachments` (10), `mail.maxAttachmentBytes` (10 MiB) and `mail.maxMessageBytes` (20 MiB) bound one mail. The attachments must also fit the memory of the call, else `attachment_too_large`. `mail.limits()` gives the five limits and the resolved `packageSendsPerMinute`.
- **Auth templates and server code.** `mail.send` refuses the name of a template of auth, so a forged link cannot go out as a mail of auth. It cannot stop server code from writing a mail that looks like a mail of auth with `subject` and `text`. Server code is trusted.
- **Error codes.** `invalid_request`, `invalid_email` (a bad address), `not_found`, `rate_limited`, `too_many_recipients` (over `mail.maxRecipients`), `attachment_too_large` (over `mail.maxAttachmentBytes` or the memory of the call), `limit_exceeded`, `mail_refused` (a 5xx, or each recipient refused with at least one 5xx), `mail_deferred` (the mail was certainly not sent: a fault before or during the connect, TLS or AUTH, a 4xx, or each recipient refused with a 4xx; a retry is safe), `mail_failed` (the outcome is unknown: the connection failed after the whole mail was sent) and `unavailable_here`. `limit_exceeded` is over `mail.maxAttachments` or `mail.maxMessageBytes`, or a call that has too many mails and fetches in flight.
- **Rate limit.** `mail.sendsPerMinute` bounds the mails of server code in a fixed window of 60 seconds, on the clock of the database. One call is one mail, whatever its number of recipients. A call counts after the checks of its options and limits, also when it fails later (`invalid_email` when the server parses an address, `not_found`, a mail over `mail.maxMessageBytes`, an SMTP failure). The check runs before the wait for a connection. The mail of auth is not counted.
- **Rate of a package (final fix M2).** The deployment key `mail.packageSendsPerMinute` (1 to 10 000) bounds the mails of one package in its own fixed window of 60 seconds. When no layer sets it, its value is half of `mail.sendsPerMinute`, rounded down, at least 1 (30 for 60); `config show` gives the derived value. A call takes one slot of the window of its package and one of the total, all or none, under one lock. The `rate_limited` message names the key of the full window. The mail of an email proof counts in both. A set value at or above `mail.sendsPerMinute` writes one warning at the start of `serve`. The router pins the key at 30, the derived value of its pinned total of 60.
- **Byte budget (final fix S2).** The mails of server code in flight share a budget of (`mail.smtp.pool` + 1) × `mail.maxMessageBytes`, in permits of 1 KiB, owned by the `MailService`. A send takes an upper bound of its encoded size (base64 of each part, each header text two times, a fixed part for each part) before the build, and holds it until the transport ends, on each path. When the budget is full, the send waits. The build makes the formatted bytes once, for the size check and the send, and drops the `Message`. The SMTP path drops the attachment bytes of the request after the build. The budget bounds the encoded size of the mails in flight, not all of their memory: during the build a send briefly holds about 3 × the bytes of its attachments (the bytes of the request, the copy of lettre and the formatted text). The blocking build and the blocking capture write hold the part of the send in their closures, so a dropped call gives it back only when that work ends.
- **Hidden characters (final fix M1).** The hidden set is the control characters and one explicit table of ranges: each character of General Category Cf, U+2028, U+2029, U+034F, U+115F, U+1160, U+2800, U+3164, U+FE00 to U+FE0F, U+E0100 to U+E01EF and the tag block U+E0000 to U+E007F. The read (`ferrobase-js`), the builder (`ferrobase-mail`) and `web/mail.js` hold the same table; tests compare the three on every `char`. The log of a reply replaces each control character with a space, removes each other hidden character (so it cannot split an address), and each word with `@`, U+FF20 or `%40` with `<address>`.
- **Spaces in a name (final fix M4).** A name and a filename have no white space at the start or the end, and no two white space characters in a row.
- **Encoded words (final fix S1).** A header text that holds `=?` (a subject, a name, a filename, the value of the header of the app) is sent as an RFC 2047 encoded word, and a filename as RFC 2231, so a mail client cannot decode a literal encoded word into other text. A text without `=?` keeps its form.
- **Retries.** The retry of a failed `mail.send` is the retry of the job. A retry after `mail_deferred` is safe. A job that retries after `mail_failed` can send the mail two times.
- **Not proved.** The tests use the dev CA, not the Mozilla roots on a real relay. No test waits for a real time limit of a relay. `AUTH CRAM-MD5` and OAuth are not supported. A mail of auth that the crash of the server drops is not sent again.
- **Crates (section 14).** `lettre` has no `hostname` feature. `minijinja` has no `serde` feature.

## 8. Sub-part 1e-4: log delivery

- **Log database.** A second SQLite file, `<data>/db/logs.sqlite`, with its own writer thread. It is not the main database: a log line must not wait for the single writer or go into the change capture. Table `logs (id INTEGER PRIMARY KEY, at, level, target, message, fields (JSON), spans (JSON), request_id)`. A layer of `tracing` sends each event at or above `log.sqliteLevel` (default `info`) to a bounded channel (10 000 lines); a full channel drops the line and counts it, and one `warn` line in each minute gives the count. Lines are written in batches. The trim deletes lines older than `log.keepDays` (default 14). `ferrobase logs [--level] [--since] [--grep] [--json]` reads the file with a read-only connection, also while the server runs.
- **Sentry.** `sentry` with its `tracing` layer: events at `warn` and above are Sentry events; `info` events are breadcrumbs. Keys: secret `log.sentry.dsn` (with no DSN, no Sentry), `log.sentry.environment`, `log.sentry.sampleRate` (default 1.0). The release is the version of the binary. `send_default_pii` is off; `before_send` removes the request data and keeps only the fields of `tracing` events, which hold names, ids, counts and codes (3a spec 12.2, item 6). A panic goes to Sentry through the `panic` integration.
- **The start of the subscriber.** The stderr layer starts first, as today. The SQLite and Sentry layers are added through a `reload` handle after the settings and the secrets load, so the lines of the early start go to stderr only. A new DSN through `secret set` makes a new Sentry client.
- Tests: a line at each level reaches the file or not, by the setting; a full channel drops and counts; a test Sentry transport records each envelope, and an envelope holds no value of a record field; the trim.

### 8.1 Changes made during the build

- **Crate.** A new crate `ferrobase-log` holds the line, the layer, the log database, the reader and the Sentry client. It depends on `ferrobase-data` only. The binary holds the keys, the watch of the DSN and `ferrobase logs`.
- **No `sentry-tracing`.** The `tracing` layer of `sentry` captures on the hub of the current thread, so a new client does not reach it. It also sends the field `message` of server code. The crate converts a line to a Sentry event itself. `sentry::init` is never called, because it reads env names and the proxy names. The options are built by hand. Each client has its own hub.
- **What Sentry gets.** Sentry never gets the message text of a line. The Sentry message is the static call site `<target> <file>:<line>` and the level. The full line stays in the log database, and `request_id` links the two. A field of ferrobase code goes only when its name is on an allow list and its value is a number, a bool or a short text. Each other text is `[in the log database]`. A line from a dependency sends no field. This replaces ruling 8 of the plan, and the text of that ruling is updated.
- **Server code.** The `context` of server code goes to Sentry only with the shape `^[a-z][a-z0-9_.-]{0,63}$`. Else a placeholder goes. Its `message` and `extra` never go.
- **Panic.** A panic sends its place in the code and a fixed text, never its payload. The hook chains to the hook that was there. It skips the thread of the Sentry transport. With `log.sqliteLevel = off`, the panic hook and Sentry still start.
- **Transport.** Our own transport reads no proxy variable, follows no redirect and has time limits. On Linux, `SSL_CERT_FILE` and `SSL_CERT_DIR` change the trust roots. A DSN is accepted only with `https`, or with `http` for a loopback host.
- **Close.** The old client has a total deadline of 5 seconds at the stop and at a change of DSN. The rest of its envelopes is dropped. After `sentry_transport_failed`, the same DSN is not tried again until the secret changes. A DSN read error turns Sentry off, with one warning.
- **Queue.** The queue of the log database holds at most 10 000 lines and 64 MiB. A drop is counted, and one `warn` line in each minute gives the count. A line after the stop is counted as dropped.
- **Stored format.** `logs.sqlite` has `user_version` 1, `at` in milliseconds, lower-case levels, and JSON text in `fields` and `spans`. A file of another version is replaced. A line keeps at most 64 fields and 16 spans, and a text is cut at 8 KiB.
- **File rules.** The server makes `db/` with mode 0700 and the file with mode 0600. It refuses a link, a file of another user and a file with more than one link. The server sets mode 0600 on an existing file of its own user that has group or other bits. `ferrobase logs` refuses such a file. The data directory is resolved before the file is opened.
- **`ferrobase logs`.** Flags: `--data`, `--level`, `--since` (`<n>s`, `<n>m`, `<n>h`, `<n>d` or RFC 3339), `--grep`, `--limit` (default 1 000) and `--json`. `--grep` is plain text, and it matches the escaped JSON of the fields. The text output escapes the whole line. A row text is read up to 16 MiB. The command opens the file read-only and changes nothing.
- **Keys.** `log.sqliteLevel` (`off`, `error`, `warn`, `info`, `debug`, `trace`; default `info`), `log.keepDays` (1 to 3 650, default 14), the secret `log.sentry.dsn`, `log.sentry.environment` (default `production`) and `log.sentry.sampleRate` (default 1.0). The env names are `FERROBASE_LOG_*`. A TOML float is read as its text, and the parse of each key decides. An integer key refuses `8080.0`.
- **Order.** The stderr layer and the delivery layer (filter off) start first. The log database opens after the data-directory lock and before the app loads. Sentry starts after the auth service opened, because the DSN is a secret. The watch of the DSN follows `Secrets::changes()`.
- **`dev` and `test-server`.** They have no log database and no Sentry.
- **Crates (section 14).** `sentry` has no `tracing` feature.
- **Not proved.** A send to the real Sentry service over HTTPS (the tests use a plain HTTP server on a loopback address). A full disk while the writer writes. A panic whose flush takes more than 2 seconds. The lines of a process that is killed before the writer wrote them (at most one queue is lost). Sample rates between 0 and 1.

## 9. Sub-part 1e-5: S3 and thumbnails

- **The store.** `trait BlobStore { put(hash, temp file), open(hash, range) -> stream, delete(hash), exists(hash) }`. The local store of 1e-2 and an S3 store. Keys: `files.store` (`local` or `s3`), `files.s3.endpoint`, `files.s3.region`, `files.s3.bucket`, `files.s3.prefix`, `files.s3.pathStyle`, `files.s3.accessKeyId`, secret `files.s3.secretAccessKey`, `files.s3.redirect` (default true).
- The S3 requests are signed by `rusty-s3` and sent by the workspace's `reqwest`. A blob over 16 MiB is sent as a multipart upload. A download after the access check is a 302 to a presigned GET with a life of 5 minutes (or a proxy when `redirect` is false).
- A store changes only with a copy: `ferrobase files migrate-store --to s3` copies each blob and then switches the key.
- **Thumbnails.** A `file` field with `thumbs: ['200x200', '800x0']` (width × height, 0 keeps the ratio, at most 4 sizes, at most 2048 each). `GET /api/files/<id>/thumb/<size>` (and signed) makes the thumbnail at the first request, as WebP, keeps it as a blob, and records it in `_file_thumbs (hash, size, thumb_hash)`. Decode with `image` limits: 50 megapixels and 256 MiB of memory, on a blocking thread, at most 2 decodes at one time. A file that cannot decode answers 415 and is recorded, so it is not decoded again.
- Tests: an S3 test server in `test-support` (axum, in the process) that checks the signatures; multipart; a presigned URL; a decompression bomb (a small PNG of 30 000 × 30 000) is refused by the limits; EXIF orientation.

### 9.1 Changes made during the build

- **Crates.** `BlobStore` is in `ferrobase-data`. A new crate `ferrobase-s3` holds the S3 store, its configuration and, with the feature `test-support`, the test S3 server and its SigV4 verifier. A new crate `ferrobase-thumbs` holds the thumbnail work. The binary holds the keys, the start of the store, the routes and the command.
- **Trait.** `BlobStore` also has `presign_get` and `identity`. Its async methods return boxed futures. The temp files of uploads, thumbnails and `migrate-store` are always in `<data>/files/tmp`.
- **Key layout.** The object key is `<prefix>/sha256/<h[0..2]>/<h[2..4]>/<hash>`. A thumbnail has the same layout. The prefix has no `/` at its start or end.
- **Store record.** The private table `_file_store` holds one row: `local` or `s3 <endpoint> <bucket> <prefix>`. No row means `local`. A start with another store stops, and the message names `ferrobase files migrate-store`. A new deployment (no blob) takes the configured store. The row is written after the probe, so a refused first start records nothing.
- **Thumbnail table.** `_file_thumbs` has the columns `hash`, `size`, `thumb_hash`, `bytes` and `at`. A row belongs to a blob, not to a file id. `thumb_hash` NULL records a failed decode.
- **Client.** The S3 client is our own `reqwest` client: no proxy, no redirect, connect time-out 10 s, read time-out 150 s (the plan said 60 s, which fails a PUT of 120 s). No `AWS_*` env name has an effect. The endpoint is `https`, or `http` for a loopback host only.
- **Keys.** `files.s3.region` defaults to `us-east-1`, `files.s3.pathStyle` to `false`. The endpoint, bucket and access key id are required. A bucket has no `..`, is not shaped like an IP address, and a dotted name needs `pathStyle`. The env names are `FERROBASE_FILES_*`. With `files.store = local`, a set `files.s3.*` key gives one `warn` line.
- **Time limits.** Each request has a deadline on the clock of the database: 30 s to the status line, 120 s for a PUT, 30 s between two chunks of a download, 5 minutes for the complete of a multipart upload (a HEAD runs before an abort, so a late success is not undone). A download also has a floor of 16 KiB for each second of waiting, after 60 s. At most 16 requests and 64 open downloads run at one time.
- **Multipart.** A blob over 16 MiB is sent in parts of 16 MiB, one after the other. A crash leaves parts in the bucket, and a lifecycle rule of the bucket removes them. `put` always sends the bytes: it does not skip an object that exists, because a DELETE of the sweep that timed out can still be done by the service later. The key needs `s3:ListBucket` for the HEAD of `migrate-store`.
- **Delete.** An S3 DELETE answers 2xx for a missing key, and so does a service that answers 404. Both mean "deleted" for the sweep.
- **Start probe.** One HEAD of the bucket after the store check. A 3xx, 4xx (except 408 and 429), 405 or 409, or an answer that is not S3, stops the start. A 5xx, a time-out or a connect error warns and skips the start sweep.
- **Sweeps.** The start sweep stops at the first DELETE that ends in a time-out or a connect error, and also after 30 s in all. The hourly sweep stops at the first time-out or connect error too, and the next hour tries again. The trash rows of a stopped sweep stay.
- **Redirect.** A GET is a 302 after the access check and the `If-None-Match` check, with `Cache-Control: no-store`, `Referrer-Policy: no-referrer` and `nosniff`. A HEAD is never a 302 (the presigned URL is signed for a GET): it is answered from the row of the file or the thumbnail, with the headers of the GET and no S3 request, on each store. The life of the presigned URL is at most 300 s, or the rest of a signed URL. An S3 answer has no sandbox policy, so a start with the redirect on and a bucket origin equal to the app origin stops. A bucket on a subdomain of the app passes and is same-site. `text/plain` is an attachment on the redirect path.
- **Thumbnail route.** The signed URL of a file also opens its thumbnails, with `/thumb/<size>` before the query. `<size>` is the exact text of an entry of `thumbs`. Each other case is `404 not_found`.
- **Geometry.** `WxH` is a cover with a center crop. A side 0 keeps the ratio. The scale is at most 1. The EXIF orientation applies, and an animation gives its first frame. The output is lossless WebP, because `image` writes no lossy WebP. A large source is first scaled in 8 bit to at most twice the box, then exactly, so a 50 MP photo works at a box of 2048.
- **Limits.** The source is at most 64 MiB, the image at most 50 MP, and a side at most 16 383. The decoder gets 256 MiB. A JPEG decode reserves a worst-case estimate of the working memory of `zune-jpeg` from the header, so some large progressive or CMYK JPEGs get no thumbnail. At most 2 decodes run at one time; the copy of the source runs before the decode permit, so the permit covers only the decode and the encode. At most 4 source copies exist at one time: a copy permit is taken after the key and before the copy, inside the same 30 s deadline, and it goes with the temp file when the decode ends (at most 4 × 64 MiB of temp disk). At most 64 requests make or wait for a thumbnail, from the first wait to the store of the WebP. A request whose wait and copy take 30 s, or that comes past the 64, gets `503 server_busy`.
- **Failed decodes.** A decode that fails, a decoder panic, a source over a limit and a cut JPEG answer 415 and are recorded. A store or disk fault, a missing blob and a source that ended early are a 500 and are not recorded. The source copy must have the size and the SHA-256 of its row.
- **Dependencies.** `jiff` 1 is a new direct dependency (the time of a signature). The SIMD code of `zune-jpeg` and `moxcms` is `unsafe` code of a dependency: our own `forbid(unsafe_code)` does not cover it. A fault in it on hostile input is not proved against.
- **`migrate-store`.** It runs only with no server and holds the data-directory lock. It copies the blobs of `_files` and the thumbnail blobs in pages of 100, reads each copy back, and records the new store after the last copy. It never deletes a blob. The blobs in the trash stay in the old store. A move back keeps stale blobs. A thumbnail row whose blob is missing in the source is dropped and made again on request. A file blob that is missing stops the copy. The read-back doubles the transfer on S3.
- **`dev` and tests.** `dev`, `test-server` and `ferrobase-test` always use the local store.

## 10. Sub-part 1e-6: backups

- **The copy.** The SQLite online backup API (`rusqlite` feature `backup`) from a connection of its own, in steps of 1 000 pages, so the writer goes on. The copy is checked with `PRAGMA integrity_check` before it counts.
- **A backup set** is a directory (local) or a prefix (S3): `<id>/manifest.json` (format 1, the binary version, the schema version, the database id, the backup owner id, the time, the kind, the SHA-256 of each part), `<id>/db.sqlite`, and for a scheduled backup the blobs of `_files` and the Yjs parts. Blobs are content-addressed, so a target keeps one pool `blobs/` and each set lists its hashes: a set copies only the blobs that the pool does not have.
- **Yjs data.** Each part that keeps data out of the main database registers a backup part (`BackupParts::register(name, source)`). Part 2d registers the Yjs store when it keeps one; data that is in the main database is in the copy.
- The log database is not in a set.
- **Kinds.** `pre-migration`: before a start runs a pending migration, `serve` makes a database-only set in `<data>/backups/pre-migration/` and keeps the last 3. `scheduled`: by `backup.schedule` (a cron text of 3b, UTC; none by default), with blobs and Yjs data, to `backup.target` (`local` with `backup.dir`, or `s3` with the `backup.s3.*` keys), keeping `backup.keep` sets (default 7). `manual`: `ferrobase backup now`.
- **The key.** A set never holds `secret.key` or `.env` (1c section 10). A set to S3 is encrypted: XChaCha20-Poly1305 in the STREAM form of the `aead-stream` crate, chunks of 64 KiB, with a key from the env only (`FERROBASE_BACKUP_KEY`, base64url of 32 bytes), because a restore runs before any database exists. A set on the local disk is not encrypted (it is on the disk of the data). The manifest holds a check value of the backup key.
- **Restore.** `ferrobase backup restore <set> --data <dir>` with no server on `<dir>`: it checks each hash, puts the database and the blobs in place, and gives the database a new id (`replace_database_id`), so each client takes snapshots, and a new backup owner id (10.1, "One owner"). It prints what a restore with another master key loses (the TOTP enrolments, the provider secrets, the `_secrets` rows, each session).
- Tests: a backup while writes run is a consistent database; a changed byte of a set fails the restore; a scheduled set copies only new blobs; the pre-migration set exists before the first statement of the migration; a restore gives a new database id; an S3 set does not open with another key.

### 10.1 Changes made during the build

- **Crate.** A new crate `ferrobase-backup` holds the backup key, the encrypted format, the copy, the manifest, the parts, the two targets, the writer, the prune and the restore. The binary holds the keys, the step before a migration, the scheduled service, the control ops and the commands. `ferrobase-auth` has a hook for the control ops of another part (`ExtraOps`) and a read-only check of a master key (`key_fits`).
- **STREAM.** The STREAM code is in the crate `aead-stream` 0.6.0 (`EncryptorBE32`, `DecryptorBE32`), not in a feature of `aead`. Section 14 is corrected.
- **Key.** `FERROBASE_BACKUP_KEY` is one allowed env name of the registry. It is not a key and not a secret. Two sub-keys come from it with HMAC-SHA-256: one encrypts, and one makes the check value that the manifest holds. A key that is not valid is refused with a message that never holds its text.
- **Encrypted format.** A header of 40 bytes (the magic `FBBK`, the version, the check value, 19 bytes of nonce prefix), then chunks of 64 KiB. The associated data of a chunk is the header and the name of the object, so no chunk moves to another place. The reader checks the key before it decrypts, and refuses a file with no last chunk or with bytes after it.
- **Pool names on S3.** The name of a pool object on S3 is an HMAC of the hash of the blob, made with the backup key. The bucket owner then cannot test whether a known file is in the pool. The bucket owner still sees the object sizes, the time and the kind of each set, the number of blobs of a set, and the size of each database. A new key needs a new prefix: a prefix whose owner record another key sealed is refused with "this target was sealed with another backup key; use the old key or a new prefix" (`other_key`). A local pool uses the hash as the name.
- **Layout.** A target has `owner`, `sets/<id>/` (`manifest.json`, `db.sqlite`, `blobs.txt`, `parts/<name>`, `seal`) and the pool `blobs/sha256/<aa>/<bb>/<hash>`. A set counts only when its `seal` exists. A set with no seal is deleted by the next prune.
- **Set id.** The id is `<UTC time>-<kind>-<8 hex>`. Two sets in one second sort by their random part.
- **Manifest.** The manifest has the members `id`, `encrypted`, `keyCheck`, the sizes of the parts, `count` of `blobs.txt` and `blobBytes`. `blobBytes` is the bytes that this set copied to the pool, not the size of all its blobs. `schemaVersion` is `null` for a set before a migration and for a set of the direct path.
- **One owner.** A target (a directory or a prefix) belongs to one deployment. The owner is the backup owner id, not the database id: 16 random bytes in `_meta('backup_owner_id')` (a BLOB, shown as 32 hex characters), made at the first set under the writer lock or the data-directory lock with static SQL. A data step, a start after an unclean stop and `ferrobase data new-id` give a new database id and never change the backup owner id, so the deployment keeps its targets and its prune keeps deleting its older sets. An `owner` record with the backup owner id is written before the first set; the manifest holds it as `owner` (and the database id, for information). A target with another owner is refused for a write, a prune and a list. The plan said that a target can be shared; this ruling replaces it. Two deployments need two prefixes. A restore writes a new backup owner id into the restored database, so the old target refuses it and it needs a new prefix. A file-level copy of a data directory keeps the backup owner id: it must use a new prefix, and the copy and the original must never run on one target. To recover from a wrong owner, remove `<prefix>/owner` only when the target is truly yours.
- **Prune.** The prune runs under the writer lock, for the same span as the set. It keeps the newest `keep` sealed sets. It deletes a blob of the pool only when no kept set names it, and it deletes no blob when a kept list cannot be read.
- **Kinds.** `pre-migration` sets keep 3 and a failed set stops the start before any migration statement. A new database (no migration applied) has no set before its first migration. `scheduled` sets use the cron of 3b in UTC, and a time that passes while the server is stopped is not made up. `manual` sets are made through the control socket, or under the data-directory lock when no server runs.
- **One set at a time.** A scheduled time during a set is skipped with one warning, and `backup now` during a set gives `backup_running`. At the stop, the service waits for the running set. The copy checks the stop after each step of 1 000 pages, but the last step of a copy after four restarts (`step(-1)`) does not, so a stop can wait for one whole copy. The copy of a blob checks the stop between its chunks of 64 KiB: the read from the store, the encryption and the upload (and between the parts of a multipart upload, which is then aborted). The upload of the database file and of the other set files does not check it.
- **`backup.dir`.** It must be absolute, with no `..`, and not the data directory, a parent of it, or a place in `db`, `files`, `restore`, `replaced`, `backups/pre-migration` or `backups/work`. The check runs at the start and at each run.
- **Keys.** The keys are `backup.schedule`, `backup.target`, `backup.dir`, `backup.keep` (1 to 1 000, default 7) and the `backup.s3.*` keys, which have the rules of `files.s3.*`. The env names are `FERROBASE_BACKUP_*`. The secret `backup.s3.secretAccessKey` comes from the env, `.env` or the secret store in `serve` and in `backup now`, and from the env and `.env` only (`FERROBASE_BACKUP_S3_SECRET_ACCESS_KEY`) in `backup list` and `backup restore`. The IAM policy needs `s3:ListBucket`, `s3:GetObject`, `s3:PutObject`, `s3:DeleteObject` and `s3:AbortMultipartUpload`. An S3 target with a schedule stops the start when the backup key or the secret is missing; with no schedule the start goes on with one warning, and `backup.now` and `backup.list` answer `backup_not_ready` with the name of what is missing.
- **Blobs.** A set holds the blobs that `_files.hash` and `_file_thumbs.thumb_hash` of its copy name. The writer holds the sweep of the files service while it copies, so no blob is deleted under the copy. A missing or changed blob fails the set.
- **Restore order.** The restore checks every hash first, puts the files in a staging directory `<data>/restore/<id>/`, and adds the blobs that the local store lacks (a blob that is there is not hashed again). An S3 object is decrypted straight into the staging directory (or the temp area of `<data>/files`): no copy goes to the system temp directory, so the disk space is the staging space only. The work directory of the S3 target is `<data>/restore/work`, removed at the end. Only then does the database get a new database id and a new backup owner id, and its `_file_store` row is removed: the restored deployment starts with `files.store = local`, or runs `files migrate-store --to s3`. The restore writes nothing to the target.
- **Switch.** With `--replace`, the old `db/` and the part files go to `<data>/replaced/<time>/`; with and without `--replace`, an old `<data>/backups/` goes there too (its owner records belong to the deployment that made them). Nothing is deleted. A marker `<data>/restore/switching` is written before the first rename. While it exists, the database open refuses, so every start refuses until the same restore is run again. The rerun finishes from its staged copy (it hashes the stage again and reads no target). The text of the marker has each flag of the first run and the name of its `replaced/` directory: the rerun moves the rest of the old files there and reports that directory.
- **Stray objects.** A list of the sets or of the pool that meets objects of another form skips them and logs one `backup_stray_name` line with their count.
- **Master key.** After the switch the restore compares the master key of the data directory with the restored database, and prints a warning when they do not fit: another master key loses the TOTP enrolments, the recovery codes, the provider secrets, the `_secrets` rows and each session. The restore also says that the restored database has a new id and a new backup owner id, and needs a new backup directory or prefix.
- **Commands.** `ferrobase backup now|list|restore|new-key`. `list` always reads the target by itself and read-only, never through the socket, so it works while a set runs and never answers `backup_running`. It claims no owner, and it makes no lock and no directory. When the data directory has no database, `list` shows the target of the settings. The socket op `backup.list` answers `backup_running` on a local target while a set runs, but the command does not use it.
- **Dependencies.** The `rusqlite` feature `backup` is used. `aead-stream` 0.6.0 is a new direct dependency of `ferrobase-backup`.
- **Tests.** The crate `ferrobase-backup` has the feature `test-support`, which turns on `ferrobase-s3/test-support` (the test S3 server). It has no self dev-dependency, so the CI steps that use `--workspace` need no change. A backup to a real S3 service, a crash of the process in the middle of a set or a restore, a set larger than 512 MiB, and the restore of a Yjs part (no part is registered yet) are not proved.

## 11. Sub-parts 1e-7 (push) and 1e-8 (TLS)

### 11.1 Push

- The core table `_push_devices (id, user, platform ('ios' or 'android'), token, bundle, environment ('production' or 'sandbox'), created_at, last_seen_at, disabled_at, disabled_reason)`, unique `(platform, token)`. A private table of auth: the delete trigger of 1c deletes a user's rows.
- Routes: `POST /api/push/devices` `{platform, token, bundle, environment}` (a token moves to the caller when another user had it); `GET /api/push/devices` (own); `DELETE /api/push/devices/<id>` (own).
- APNs: HTTP/2 to Apple, a provider token (ES256 JWT, `jsonwebtoken`) made again each 50 minutes. Keys: `push.apns.teamId`, `push.apns.keyId`, secret `push.apns.key` (the `.p8` text), `push.apns.topic`.
- FCM HTTP v1: secret `push.fcm.serviceAccount` (the JSON), an OAuth2 token from a JWT grant (RS256), kept until 5 minutes before its end.
- A device that the service calls not valid (APNs 410 or `BadDeviceToken`; FCM `UNREGISTERED`) is disabled in the same step.
- `push.transport`: `capture` (the default; `<data>/captured-push.jsonl`, mode 0600, the last 100 in memory) or `send`.
- Server code: `push.send({users | devices, title, body, data, badge, sound, collapseKey, ttlSeconds})` gives a count of sent, failed and disabled.
- Tests: a test APNs server (HTTP/2, TLS with the dev CA) and a test FCM server in `test-support`; a 410 disables the device; a token of another user moves; the JWT renews at its time on the test clock.

### 11.1.1 Changes made during the build

- **Crate.** A new crate `ferrobase-push` holds the message, the APNs client, the FCM client, the capture transport, the fan-out (`Pusher`) and, with `test-support`, a test APNs server (HTTP/2 over TLS) and a test FCM server. It depends on `ferrobase-data` only (for the `Clock`). `ferrobase-auth` holds the table and the device functions. `ferrobase-js` holds the trait `AppPush` and does not depend on the crate. The binary holds the keys, the service, the routes, the control ops and the command.
- **HTTP/2.** `reqwest` has the feature `http2`. The APNs client calls `.http2_prior_knowledge()`. The FCM client and the four other owned clients (S3, log delivery, OIDC, the server code `fetch`) call `.http1_only()`, so the feature changes nothing for them. The test clients pin ALPN.
- **Listeners are HTTP/1.1 only.** The feature `http2` also turns HTTP/2 on in `axum::serve`. A listener of `serve`, `test-server` or `dev` therefore cuts a socket that starts with the HTTP/2 preface, before the head limit. A test sends the preface (h2c) and gets no HTTP/2 answer.
- **OIDC client.** The OIDC client now has `.no_proxy()` and a fixed error text. This gap was older than push.
- **Signers.** `jsonwebtoken` signs the JWTs and reads DER keys. Our code reads the PEM text. The FCM key goes from PKCS #8 to PKCS #1 with `rsa` 0.10 (a key under 2048 bits is refused). `rsa` 0.10 deprecates the old names `RsaPrivateKey` and `RsaPublicKey`; the code uses `rsa::PrivateKey` and `rsa::PublicKey`. `p256` (features `pkcs8` and `arithmetic`) is a direct workspace dependency, for the fixed test keys of the test servers. `rsa` and `p256` are in the lock already. `h2` 0.4.21 is the one new package of the lock (it comes with the `reqwest` feature). No `a2`, no `fcm_v1`.
- **Table.** `_push_devices` has `CHECK` constraints on `platform` and `environment`, a unique index on `(platform, token)` and an index on `user`. It is in `PRIVATE_TABLES`, and it is not in `WRAPPED`: a token alone lets nobody send a push, but a stolen database file shows the tokens. The delete trigger of auth deletes the rows of a deleted user.
- **Registration.** A device row for each token, with these rules. An iOS token is stored in lower case (the APNs client refuses upper-case hex). A user has at most 20 devices: the 21st deletes the row with the oldest `last_seen_at`. A token that another user has moves to the caller and gets a **new id**, so a device id never changes its owner. An iOS bundle must equal `push.apns.topic` when that key is set. The answer never holds the token.
- **Routes.** An impersonation session may `GET` the devices but not `POST` or `DELETE` (403 `not_allowed`). The scope is `read` for `GET` and `write` for the others. A row of another user and an unknown id are both 404. The body is at most 4 096 bytes and is read within 30 s of the clock. The routes are in `serve`, `test-server` and `dev`; `serve` and `test-server` give them the plain HTTP rule of `serve` (loopback and `http.trustedProxy`, as the routes of auth and of files), and `dev` gives them its own rule.
- **Disabled users.** A user who is disabled gets no push. The rows stay.
- **Sign-out and reset.** A sign-out everywhere (R5), the sign-out of a user by a manager (R47), a password reset (R14), an operator password set, an MFA reset and a `lost_method` mark of the OIDC provider guard delete all the `_push_devices` rows of the user, in the same transaction as the end of the sessions. A phone that an intruder registered then gets no more pushes. The user registers its own phones again at the next sign-in. A password change by the user (R12) does not delete them.
- **Keys.** The keys are `push.transport`, `push.apns.teamId`, `push.apns.keyId`, `push.apns.key`, `push.apns.topic`, `push.fcm.serviceAccount` and the new key `push.sendsPerMinute` (default 600, 1 to 100 000). The env names are `FERROBASE_PUSH_*`. `teamId`, `keyId` and `topic` are given all three or none. `dev` and `test-server` always capture, and `test-server` ignores the `FERROBASE_PUSH_*` names. `serve` does not reload the settings: the topic that it read at the start stays current.
- **Rate.** `push.sendsPerMinute` bounds the device notifications of server code in a fixed window of 60 s. A call counts its devices before it sends, all or none. The op `push.test` counts too.
- **Answer.** `push.send` answers `{sent, failed, disabled}`. `disabled` is the number of rows that the call really disabled (the count of the write): a device that registered again during the send, or whose disable failed, is not in it, so the sum is at most the number of devices tried. A disabled device, a disabled user and an unknown device add nothing. A call has 1 to 100 users or 1 to 500 devices.
- **Limits of the message.** The APNs body and the FCM message must each be at most 4 096 bytes, for each call, whatever the platforms. An APNs body of 4 096 bytes always fails the FCM check, because the FCM form is larger: the tests pin APNs 4 097 refused, FCM 4 096 passed and FCM 4 097 refused. `title` and `body` refuse the bidi controls and U+2028 and U+2029. LRM, RLM and ALM stay allowed: they cannot override text. A limit is checked before any wait.
- **Endpoints.** The endpoints and the roots are a value of the code. Only the tests build other endpoints. The endpoints return `Result`.
- **APNs and FCM answers.** An FCM grant answer 400, 401 or 403 is `auth`, 429 is `throttled`, and 5xx is `unavailable`. A failed grant is remembered until the generation of the secret changes or 60 s pass, so a bad credential costs one grant request for each call, not up to 500. A transport fault at the grant is remembered the same way. A grant that the device deadline cut is remembered as `unavailable`. A device future that panics is `Failed(internal)`, and the other devices are kept.
- **Disable.** A device that the service calls invalid is disabled in the same call, only when its token is the same and its `last_seen_at` is earlier than the start of the call. The start is taken before the device read, so a registration during the send is not undone. This replaces "not later than". A call that its deadline cut in the middle of the fan-out stays charged, and it does not disable the devices that it learned are invalid: such a device lives until the next send.
- **Capture.** A line is `{at, device, user, platform, environment, bundle, payload}` and holds no token. The file is made with mode 0600 and `O_NOFOLLOW`, and it is at most 10 MiB: it moves to `captured-push.jsonl.1`, so the default transport of `serve` cannot fill the disk. The open refuses a file that is not regular (`O_NONBLOCK`) or that has more than one link. The last 100 lines are in memory in every build.
- **One service for each backend.** There is one `Pusher` for each backend. `dev` makes a new one with each new backend, so two exist for a short time during a restart.
- **Hook.** One hook `ServerOps` serves the backup ops and the push ops, because the hook is set one time. `serve` sets it with both, `test-server` and `dev` with push only.
- **Command.** `ferrobase push devices|remove|test|captured` goes through the control socket only. With no server it exits 1 with `server_not_running`. It makes no lock file.
- **Client helper.** `auth.push` has `registerDevice`, `devices` and `removeDevice`. `RouteRequest` has an optional `api: 'push'`. Nothing is called at sign-out: an app calls `removeDevice` before `signOut`.
- **Tests.** A parse failure of a stored row cannot be tested, because the `CHECK` constraints forbid such a row; the code path stays as `Failed(rejected)`. Not proved: a send to the real APNs and FCM services (the tests use in-process servers with a test CA and fixed test keys; the answers of Apple and Google are taken from their documents), the system roots of the push clients on a real host, an APNs answer that the plan does not map (for example `TooManyProviderTokenUpdates` is a failure `auth`), a real phone that gets a notification (the native module of the app is not part of 1e), and HTTP/2 flow control with 500 devices.
- **For the owner.** These decisions are hard to reverse. Each is decided, and the owner can veto it: (1) the columns and checks of `_push_devices`, the 20 devices for each user, the new id of a moved token, the token never in an answer, and the answers of the three routes; (2) the keys `push.*` with `push.sendsPerMinute`, and their env names `FERROBASE_PUSH_*`; (3) the API of `push.send`, its answer, and the limits of the message; (4) the capture file `captured-push.jsonl` and its line format; (5) the command `ferrobase push` and the ops `push.devices`, `push.remove`, `push.test` and `push.captured`; (6) `reqwest` with `http2` and `.http1_only()` on the other clients.

### 11.2 TLS

- Keys: `tls.mode` (`off`, the default; `acme`; `files`), `tls.port` (443), `tls.domains` (default: the host of the public URL), `tls.acme.directory` (Let's Encrypt; `staging` is a value), `tls.acme.email`, `tls.acme.challenge` (`tls-alpn-01`, the default; `http-01`, which also listens on `tls.httpPort`, 80, and redirects each other request to HTTPS), `tls.certFile`, `tls.keyFile`.
- `instant-acme` for the protocol; `rcgen` makes the key and the CSR; `rustls` with a certificate resolver serves the current certificate and the TLS-ALPN-01 answer.
- Tables `_tls_certs (name, chain (PEM), key (sealed), not_after, updated_at)` and `_acme_accounts (directory, credentials (sealed))`, private tables of auth. Label `ferrobase/1/wrap/tls`. In `WRAPPED`.
- Renewal when a third of the life is left; a failure keeps the old certificate, retries with backoff, and goes to Sentry.
- Listener certificates: `Tls::certificate(name) -> watch::Receiver<Arc<CertifiedKey>>` for a listener of 3c, for a name below `tls.domains`.
- With `tls.mode` on, answers get `Strict-Transport-Security: max-age=31536000`.
- Each request that a TLS listener serves carries the `TlsTransport` marker of `ferrobase-auth`: the plain HTTP rule of `serve` (plan 2026-12-14) passes such a request from each peer.
- A plain HTTP listener of `serve` on an address that is not loopback (`tls.httpPort`) applies the plain HTTP rule: a request with a bearer, each request to `/api/auth` and each upgrade of `/ws` from a peer that is not loopback and not in `http.trustedProxy` gets 403 `insecure_transport`, never a redirect.
- Tests: a test ACME server in `test-support` (the subset of RFC 8555 that the flow uses, with a CA of `rcgen`) that checks the TLS-ALPN-01 answer by a real connection; renewal on the test clock; a failed renewal keeps the old certificate. Let's Encrypt staging is a checklist of the owner.

### 11.3 Changes made during the build

The plan of sub-part 1e-8 is `docs/plans/2026-12-14-services-1e-tls.md`, with its facts in `docs/plans/2026-12-14-services-1e-tls-facts.md`. Where a line below differs from section 11.2, this section is the text that holds. The numbers are the rulings of the plan.

- **Crates (2, 3).** `instant-acme` has the feature `ring` only, not `hyper-rustls`. Each request of the ACME client goes through our own HTTP client (`ferrobase-tls::acme_http::OwnedClient`): no proxy, no redirect, `https` URLs only, a deadline of 30 s, a body of at most 1 MiB, one origin for each directory, and a fixed error word. The crate `ferrobase-tls` holds the TLS code. The crate `ferrobase-client-tls` gives each owned client its `ring` rustls configuration.
- **Provider (review of Tasks 1 and 2).** The workspace uses the `ring` provider only. `reqwest` and `sentry` have the feature `rustls-no-provider`, so no `aws-lc-rs` is built.
- **Polling (4).** The code never calls `Order::poll_ready` or `Order::poll_certificate`, because they wait on the wall clock. It polls with `Order::refresh` and waits on the clock of the database, with 1 s, 2 s, 4 s, up to 30 s between two tries. The whole issue of a certificate has one deadline of 10 minutes on that clock; an order has exactly one authorization for the name.
- **Order of merge (5).** Part 1e-7 merged first. The listener is HTTP/1.1 only, as 1e-7 requires.
- **Keys (6).** The new key `tls.bind` (a list of IP addresses; default `0.0.0.0` and `::`) is added, so there are ten keys. `tls.port` 0 is a free port. `tls.acme.directory` is `letsencrypt`, `staging` or an `https` URL. The env names are `FERROBASE_TLS_*`. With `tls.mode = off`, a `tls.*` key that is set gives one `warn` line, `tls_keys_unused`.
- **Domains (6, review of Task 7).** A `tls.domains` entry is lowered, not refused. It is a DNS name with at least two labels, and its last label has a letter, so number and hex forms of an IP address are refused. A duplicate entry is refused.
- **Bind (7).** The listener binds each address of `tls.bind`. An IPv6 address is bound with `IPV6_V6ONLY`. On a host with no IPv6, the default list starts without `::` and the start writes one `warn` line, `tls_ipv6_unavailable`. The sockets are bound before the ready line.
- **Public URL (8).** With `tls.mode` on, `http.publicUrl` must be `https`, and its host must be in `tls.domains`. With `acme`, the host is a DNS name. With TLS on and no public URL, the start stops.
- **Listener (9).** TLS 1.2 and 1.3, no client certificate, ALPN `http/1.1` and `acme-tls/1`. At most 256 connections wait in a handshake, each for 10 s. After the handshake, the HTTP/2 preface cuts the socket. Final review: the TLS listener and the listener of port 80 are served by a loop of our own (`ferrobase_tls::public_serve`, over `hyper`), because `axum::serve` gives hyper no timer. Each request head has the head limit of `serve` (30 s) from the end of the answer before it, so a later slow head is cut, and the same limit ends an idle keep-alive connection (hyper has one timer for both: the idle limit is 30 s, below the 60 s of the ruling). Each listener caps its open connections (4,096 for TLS, 1,024 for port 80, counted from the accept) and the open connections of one peer address (32, below the 256 places of the handshake queue; an IPv4 address, or the /64 of an IPv6 address). A connection over a cap is closed with no byte and counted (`ConnCap::refused`); the refusals are one `warn` line `public_conn_refused` a minute for each listener (clock of the database), with the listener, the kind (`open` or `peer`) and the count since the last line, and the peer address at `debug` only. Round 2: the io of a connection has two more limits of 30 s: no byte of an answer taken by the peer (a blocked write), and no byte of a request body (a read of a body that waits; a read that waits with no body in flight is not limited, so an upgraded sync socket is not cut by it). Either cuts the connection. The loopback listener keeps its first-head limit only: its peers are a reverse proxy that pools idle connections and speaks for many clients from one address.
- **HSTS (10).** `Strict-Transport-Security: max-age=31536000` is on each answer of `serve` with TLS on, also of the loopback listener and of port 80, and has nothing more. An answer that `hyper` makes before the router (for example, a bad request head) has no HSTS.
- **Port 80 (11).** The listener of `tls.httpPort` exists only with `http-01`. It never serves the app. It gives the challenge answer to each peer, then `403 insecure_transport` to a request with a session from a peer that the plain HTTP rule refuses, then `308` to HTTPS for each other request. This replaces the unqualified "redirects each other request to HTTPS" of 11.2.
- **Resolver (12).** One certificate for each domain, chosen by the server name; no server name gives the first domain. A client that offers only `acme-tls/1` gets the validation certificate, and no other client gets one.
- **Tables (13).** `_tls_certs (name, directory, chain, key, not_after, updated_at)` (`directory` is the ACME directory that issued the certificate; a row of another directory is not served, and an order starts) and `_acme_accounts (directory, credentials, updated_at)`. Both are in `PRIVATE_TABLES`, in `WRAPPED` with the label `ferrobase/1/wrap/tls`, and in `KEYED_TABLES`. So `reset-secrets` deletes the certificates and the account, and a restore with another master key loses them. The chain is PEM in clear; the key is sealed PKCS #8 DER; the credentials are sealed JSON. An empty key or an empty credential is refused.
- **One certificate for each domain (14).** One order for each domain, with a new ECDSA P-256 key for each order. A chain is checked (it parses, names the domain, matches its key, has not ended) before it is stored or served. A `not_before` more than 60 s ahead of now is refused, at an order and at the start, to allow for a skew of the CA.
- **Account and terms (15).** One ACME account for each directory. When the service answers `accountDoesNotExist` to a new order (a reset of the service), the order makes a new account once, stores it in place of the old one, and goes on; the line `acme_account_replaced` tells it. `tls.mode = acme` is the agreement to the terms of the ACME service; there is no separate key.
- **Renewal (16, 17).** The renewal time is `not_after - (not_after - not_before) / 3`. A failure keeps the served certificate, writes `tls_renewal_failed` with a code (Sentry gets the call site and the code), and tries again after 5 minutes, 10 minutes, and so on, up to 6 hours. One order runs at a time in a process. After a successful order of a name, the next order of the same name starts at least 5 minutes later (a certificate that is born past its renewal time does not make a loop). Orders of different names run one after the other and may follow each other at once, also when each fails. The line `tls_renewed` has `not_after_ms` and the renewal time, `renew_at_ms`.
- **Stop (21, review of Task 6).** The service ends before the control socket stops. A gate around the store closes at the end, after the tasks join, so no write goes to the database after the end.
- **`Tls::certificate` (18).** `certificate(name)` serves only names that `tls.domains` lists, not each name below them. Another name is `NotManaged`. The wait for the first certificate ends with `Stopped` when the service ends.
- **Files mode (19, 20, review of Task 6).** The certificate file must not be writable by the group or others, and the key file has no group or other bit. Both are read with `read_checked_file` of `ferrobase-config`, the one reader of the checks of the configuration file. The chain must cover each domain. Both files are read again each 5 minutes and at `SIGHUP`. Each check tests the validity again, and an expired file certificate gives one `error` line, `tls_files_cert_ended`.
- **Ready line (22).** With TLS on, the ready line has `"tls": {"port": <bound port>, "httpPort": <bound port or null>}`. `url` is still the loopback URL.
- **Test ACME server (23).** `ferrobase_tls::test_acme::AcmeServer` (feature `test-support`) checks each JWS (a nonce used once, the `url`, `jwk` or `kid`, the ES256 signature) and checks the validation by a real connection. The test flag `--test-acme-root` (27) gives `serve` the roots of that server.
- **No secret (24).** No log line, error, `Debug` text or answer holds a private key, a credential, a JWS, a nonce, an ACME URL, a key authorization or `tls.acme.email`.
- **Dev (25).** The TLS listener of `ferrobase dev` is not changed. It has no head limit after its handshake.
- **Tests from a peer (26).** The tests reach `serve` from the address of the host that is not loopback, and an in-process twin with a non-loopback address. A host with no such address fails the test.
- **Restore and reset (preflight).** The texts of the restore, of `reset-secrets` and the README say that a restore with another master key and `reset-secrets` lose the TLS certificates and the ACME account.
- **Not proved.** An order against the real Let's Encrypt (the staging checklist is for the owner), a validation from the internet, a renewal of a real certificate, a bind of port 443 or 80 with `CAP_NET_BIND_SERVICE`, a flood of slow handshakes larger than the queue, and the dev TLS listener after its handshake.

## 12. Rulings

Format: `Ruling: <what> — <why> — <cost if wrong>`.

1. Ruling: 1e is eight sub-parts in the order of section 4, each with its own plan — each ships alone and the order follows the dependencies; files are early because 3b waits — a different order costs only the order of the plans.
2. Ruling: configuration and secrets are one sub-part (1e-1) and the first — each later sub-part reads its keys and its credentials through them — none.
3. Ruling: the configuration file is TOML (`toml` 1.2.3) — an operator writes it by hand; TOML has comments and sections; JSON has no comments, YAML has many readings of one text — a file format is hard to change after deployments exist.
4. Ruling: the file is `--config <path>` or `<data>/ferrobase.toml`, never a file of the app directory — the file belongs to a deployment, not to the app's source; the app has `package.json` — an operator who keeps it in the app repository gives `--config`.
5. Ruling: the order is flag, env, `.env`, configuration file, `package.json`, `_secrets` (secrets only), default — it keeps the order of 1c and puts the deployment file above the app's defaults — an operator who expects the file to win over the env must unset the variable.
6. Ruling: a secret key comes only from the env, `.env` or `_secrets`; the env wins over the stored value — 1c already lets an env secret win over a stored provider secret; the configuration file is not private — an operator who sets a secret in both sees `hiddenBy` in `secret list`.
7. Ruling: keys are camel-case dotted names, env names are the 1c form, and each existing flag is a name of its key — one name scheme for the 44 keys of 1c and the new ones — none.
8. Ruling: paths of a run, check overrides, `--log-format` and the test flags stay flags only — a file must not move a data directory or turn off a check — `--log-format` becomes a key in 1e-4 if it is needed there.
9. Ruling: a new crate `ferrobase-config` holds the reader and the registry; the typed parse stays with each owner; `EnvValues` moves there — the auth crate and the binary both need the reader, and it depends on no part — one more crate.
10. Ruling: `_secrets` is a private table of auth, sealed with a new label `ferrobase/1/wrap/config-secret`, in `WRAPPED` and `KEYED_TABLES` — the master key, the guard, the rotation and the reset are in the auth crate — none.
11. Ruling: a secret change has effect at once through a watch channel; another setting changes at a restart — a credential is rotated while the server runs; the other settings shape threads and pools — a service that forgets to watch keeps the old credential until a restart.
12. Ruling: `ferrobase dev` reads no configuration file — a dev run must come from the app and the flags — a developer passes flags.
13. Ruling: the secret commands are `ferrobase config secret …` on the control socket of 1c — one path for changes while the server runs — none.
14. Ruling: the 3b flags of ruling 33 become keys of the section `routes` and `fetch` in the last task of the 1e-1 plan when 3b is merged then; else at the merge of 3b — the two branches run at the same time — one merge conflict in `server_code_settings.rs`.
15. Ruling: a file is a field type `file` whose value is a file id; access follows the read rules of the record that holds it — the rules stay the one access model; no file ACL table — a schema format change (`FORMAT_VERSION` + 1).
16. Ruling: blobs are named by SHA-256 in hex, in two levels of directories — content address, dedup, and the backup pool use one name — a path layout on disk is hard to change.
17. Ruling: upload is a raw body with `X-File-Name`, not multipart — one stream, no parser for a format that has had many faults — a browser form post needs `fetch`.
18. Ruling: a signed URL is HMAC-SHA-256 of the file id and the end time with the label of 1c — the label was reserved for it; no state — a signed URL cannot be revoked before its end (at most `files.urlMinutes`).
19. Ruling: HTML and SVG are always attachments; each download has a sandbox CSP — files share the app's origin — an app that wants to show uploaded HTML needs another origin.
20. Ruling: the mail queue of auth stays in memory; durable app mail is a 3a job — auth mails hold live tokens that must not be on disk — a mail lost at a crash costs the user a new request.
21. Ruling: SMTP is `lettre` 0.11.26 with rustls and `ring` — the workspace's TLS stack — none known.
22. Ruling: templates use `minijinja` 3.1.0 with HTML escape, no loader, and fuel — a known engine with a sandbox; a home-made syntax would grow — a template syntax is a public API for apps.
23. Ruling: logs go to a second SQLite file, not to the main database — no wait on the single writer, no change capture, no backup of logs — two files in `db/`.
24. Ruling: Sentry is `sentry` 0.49.6 with the `tracing` layer and the workspace's `reqwest` 0.13 — it uses the same HTTP client version — none known.
25. Ruling: S3 is `rusty-s3` 0.12.0 over `reqwest`, not `aws-sdk-s3` — a small signer with no second HTTP stack — some S3 extensions are not covered.
26. Ruling: a download from S3 is a 302 to a presigned URL of 5 minutes after the access check — the server does not carry the bytes — the URL works for anyone who has it for 5 minutes.
27. Ruling: thumbnails use `image` 0.25.10 with jpeg, png, gif and webp only, with decode limits — the formats of uploads from phones and browsers, without the decoders of rare formats — HEIC photos of iPhones get no thumbnail until sub-project 6.
28. Ruling: backups use the SQLite online backup API from their own connection — the master spec says so; it does not stop the writer — a busy database makes a backup restart its steps.
29. Ruling: S3 backup sets are encrypted with a key from the env only, `FERROBASE_BACKUP_KEY`, with XChaCha20-Poly1305 STREAM; local sets are not encrypted — a restore runs before any database exists, so the key cannot be in it; the bucket is another party — a lost backup key loses each S3 set.
30. Ruling: a restore gives a new database id — clients must not resume from sequence numbers that went back — each client takes snapshots after a restore.
31. Ruling: scheduled backups use the cron text of 3b, in UTC — one syntax — 1e-6 waits for 3b.
32. Ruling: APNs and FCM are written over `reqwest` (with `http2`) and `jsonwebtoken`, not the crates `a2` or `fcm_v1` — those are stale (2024, 2023) and bring other HTTP stacks — about 400 lines of our own code.
33. Ruling: the device table is the private `_push_devices`, reached through routes — a push token must not be readable by other users through a rule mistake — an app cannot query devices in a sync query.
34. Ruling: ACME is `instant-acme` 0.8.6 with `ring`; TLS-ALPN-01 by default — no port 80 needed; same crypto provider as dev TLS — a host that cannot take port 443 uses HTTP-01.
35. Ruling: certificates and the ACME account are in the database, sealed — one place for state, covered by rotation and backup — a restore with another master key needs a new certificate (Let's Encrypt rate limits apply).
36. Ruling (pre-flight S13 of the 1e-1 plan): a key whose value is JSON (`http.csp`) is one TOML string that holds the JSON, as in the env; a TOML table below it is refused — one parse for the env and the file — an operator writes JSON inside TOML for the CSP.
37. Ruling (pre-flight S15): the `config secret` commands also take `--public-url` and `--app` for the direct path — the direct path loads the settings of auth, which refuse a start with no public URL — one more option for an operator with no server running.
38. Ruling (pre-flight S4): `config show` and `config secret list` change nothing on disk; the direct `secret list` reads the keys with a read-only connection and no master key — a typo in `--data` must not make a new deployment — a list on the direct path cannot say if a stored value still opens.
39. Ruling (pre-flight N12): the configuration file follows one link and refuses a link to a link; the open does not wait — a chain of links hides where the file is; a FIFO would hold the start — an operator who links through two links gets a refusal.
40. Ruling (pre-flight N18): a named flag and `--set` for one key are refused as a key given two times (except for a key that repeats) — two values on one command line are a mistake — none.

## 13. For the owner

These rulings are hard to reverse. Each is decided; the owner can veto.

1. Ruling 3: the configuration file format (TOML) and its key names (stored by operators in each deployment).
2. Ruling 7 and section 5.2: the env names of the new keys (`FERROBASE_SERVER_CODE_*`, `FERROBASE_SYNC_*`, …) are a public interface.
3. Ruling 10: the table `_secrets`, its sealing and the HKDF label `ferrobase/1/wrap/config-secret` (a stored data format).
4. Ruling 15: the `file` field type and `FORMAT_VERSION` + 1 (a public API and a schema format).
5. Ruling 16: the on-disk layout of blobs (`files/sha256/aa/bb/<hash>`).
6. Ruling 17 and section 6.1: the HTTP shape of upload and download (`/api/files`, `X-File-Name`, signed URL parameters `exp`, `sig`).
7. Ruling 18: the signed URL MAC (HMAC-SHA-256 over id and end time; a crypto choice).
8. Ruling 22: the template syntax for app mail (minijinja).
9. Ruling 29: backup encryption (XChaCha20-Poly1305 STREAM, a key from env only; a crypto choice and a stored format), and the backup manifest format 1.
10. Ruling 33: the push device table and its routes, and the other push decisions of section 11.1.1 ("For the owner": the keys `push.*`, the API of `push.send`, the capture file, the command, `http2`).
11. Ruling 35: TLS state in the database, sealed with `ferrobase/1/wrap/tls`.

## 14. Crates

Checked on crates.io on 2026-12-12.

| Crate | Version | Sub-part | Note |
|---|---|---|---|
| `toml` | 1.2.3 | 1e-1 | `default-features = false`, features `std`, `serde`, `parse`. `Cargo.lock` has `toml_edit` 0.25.21 already |
| `lettre` | 0.11.26 | 1e-3 | `default-features = false`, features `builder`, `smtp-transport`, `tokio1`, `tokio1-rustls`, `ring`, `webpki-roots`. No `hostname` and no `pool` (see section 7.1). Minimum Rust 1.85 |
| `minijinja` | 3.1.0 | 1e-3 | `default-features = false`, features `builtins`, `fuel`. No `serde` (see section 7.1) |
| `sentry` | 0.49.6 | 1e-4 | `default-features = false`, features `backtrace`, `contexts`, `panic`, `reqwest`, `rustls`. No `tracing` (see section 8.1). Uses `reqwest` 0.13. Minimum Rust 1.89. `Cargo.lock` lists `sentry-tracing`, but the build does not use it |
| `rusty-s3` | 0.12.0 | 1e-5 | Default features (`rustcrypto`, `full`). Minimum Rust 1.89 |
| `image` | 0.25.10 | 1e-5 | `default-features = false`, features `jpeg`, `png`, `gif`, `webp`. Minimum Rust 1.88. Its JPEG and color code (`zune-jpeg` 0.5.15, `moxcms` 0.8.2) has SIMD `unsafe` code (see section 9.1) |
| `jiff` | 1 | 1e-5 | `default-features = false`, feature `std`. A direct dependency of `ferrobase-s3`: the time of a signature |
| `infer` | 0.22.0 | 1e-2 | In `Cargo.lock` already |
| `rusqlite` | 0.37 | 1e-6 | Add the feature `backup` |
| `aead` | 0.6.1 | 1e-6 | In `Cargo.lock` (through `chacha20poly1305`). It has no feature `stream` (see section 10.1) |
| `aead-stream` | =0.6.0 | 1e-6 | `EncryptorBE32` and `DecryptorBE32` over `XChaCha20Poly1305`. The STREAM code of RustCrypto is in this crate since `aead` 0.6. `no_std`, no `unsafe` code |
| `reqwest` | =0.13.5 | 1e-7 | Add the feature `http2`. The other owned clients call `.http1_only()`, and the listeners stay HTTP/1.1 only (see section 11.1.1) |
| `h2` | 0.4.21 | 1e-7 | Not a direct dependency: the feature `http2` of `reqwest` brings it. The one new package of the lock |
| `jsonwebtoken` | =12.0.0 | 1e-7 | In the workspace (ES256 for APNs, RS256 for FCM) |
| `rsa` | 0.10 | 1e-7 | `default-features = false`, features `std`, `encoding`. In the lock already. Turns the PKCS #8 key of the FCM service account into PKCS #1 |
| `p256` | 0.14 | 1e-7 | `default-features = false`, features `pkcs8`, `arithmetic`. In the lock already. A direct dependency of `ferrobase-push` (the fixed EC keys of the test APNs server, and a dev-dependency) |
| `ferrobase-push` | workspace | 1e-7 | A new crate (see section 11.1.1) |
| `instant-acme` | =0.8.6 | 1e-8 | `default-features = false`, feature `ring` only: no `hyper-rustls`, because each request goes through the owned client (see section 11.3). Minimum Rust 1.70 |
| `rustls`, `tokio-rustls`, `rcgen` | the workspace's | 1e-8 | Dev TLS of 5e uses them. `rcgen` also makes the key and the CSR of an order, and the test CAs |
| `reqwest`, `sentry` | the workspace's | 1e-8 | The feature `rustls-no-provider` replaces `rustls`: only `ring` is built, with no `aws-lc-rs` (see section 11.3) |
| `ferrobase-tls` | workspace | 1e-8 | A new crate: the ACME client, the resolver, the listener, the service and the test ACME server (feature `test-support`) |
| `ferrobase-client-tls` | workspace | 1e-8 | A new crate: the `ring` rustls configuration of each owned HTTPS client |

Not used: `aws-sdk-s3` (large, its own HTTP stack), `object_store` (does more than a blob store), `a2` and `fcm_v1` (stale), `rustls-acme` (owns the listener), `tera` and `handlebars` (no fuel limit).
