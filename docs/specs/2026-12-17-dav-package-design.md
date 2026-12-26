# The DAV package (WebDAV, CalDAV, CardDAV): design

Date: 2026-12-17
Status: The owner decisions of section 5 are approved by the owner (2026-12-17). The rulings of section 25 are decided by this design; section 26 lists the items that the owner should confirm.
Parent: `docs/specs/2026-11-30-ferrobase-design.md`, section 12 (the sub-projects: the DAV package is a product Rust package after sub-project 4, and its state rule waits for sub-project 9). Builds on `docs/specs/2026-12-14-packages-4-design.md` (section 12: Rust packages; section 12.8: `ferrobase-pkg-dav`, package name `dav`, planned; section 26: what 4b and 4c built), on `docs/specs/2026-12-14-js-3c-registries-listeners-design.md` (3c-1: registries, built; 3c-2 and 3c-3: listeners, deferred), on part 1c (`docs/specs/2026-12-10-auth-1c-design.md`: sign-in names, the throttle, API tokens, the transport rule), on part 1b (rules), on part 1e-2 (the files service) and on part 2a (change capture, `_seq`, tombstones).

The mark **[hard]** shows a decision that is hard to reverse: a stored format, a URL that clients keep, a public name.

## 1. Goal

The `dav` package is a general DAV server. An app maps its own collections to DAV resources with declarative registry entries. Then calendar, contacts and file clients (Apple Calendar, Apple Contacts, Finder, Thunderbird, DAVx5) read and write the same rows that the web app and the native app use.

- The data stays in the app's collections. The `dav` package owns no public collection.
- Each read and each write acts **as the signed-in user**: the rules, the hooks and the change capture of the app apply, as for a client write.
- The example app gets a package set of the shape of tinycld (`calendar`, `contacts`, `drive`). It proves the mapping, and it is at tinycld parity or better.

DAV uses HTTP on the server's normal port. It uses top-level paths of a Rust package (packages-4, section 12.6). It does not use listeners: part 3c deferred them, and DAV does not need them.

## 2. Not in the DAV package (v1)

| Item | Where it goes |
|---|---|
| WebDAV sharing (RFC 3744 ACL changes, CalDAV sharing drafts) and public links | Later. Sharing is done in the app; DAV shows what the rules let the user read |
| VJOURNAL | Later. A calendar entry supports VEVENT and VTODO only |
| The client screens: app passwords, "connect a device" help, copy-address buttons | After the port of tinycld (owner decision 11). The core API for app passwords is in scope (section 8.1) |
| iMIP (mail to outside attendees) | When the `mail` package exists. Until then an outside attendee is marked "not delivered" (section 18.4) |
| Listeners, a DAV port of its own | Not planned. DAV rides HTTP |
| Shard mode | Sub-project 9. This design adds no process-wide state (section 7.4) |
| A DAV "trash" collection, version history over DAV (DeltaV) | Not planned |
| Quota of the core | Not in the core. Section 20 says how 507 is given |

## 3. Terms

| Term | Meaning |
|---|---|
| Entry | One value that a package gives to a `dav.*` registry: one mapping of collections to DAV resources |
| Object collection | The collection of an entry whose rows are DAV resources (events, contacts, file items) |
| Parent | The row that holds objects: a calendar, an address book, a folder. Its id is the **scope** of a DAV collection |
| Raw text | The stored iCalendar or vCard text of an object row, byte for byte as a client sent it |
| Index columns | Columns of an object row that `dav` fills from the raw text, for queries and for the web app |
| Index mark | A hash of the index columns at the time of the last raw-text write (section 16.3) |
| Act-as-user handle | The core handle that reads and writes as one user, through rules, hooks and change capture (section 8.2) |
| Departure | A core record that a row left a scope: it was deleted, or its parent changed (section 8.4) |
| App password | A per-device password of a user, kept in `_api_tokens` with the kind `app_password` (section 8.1) |
| Home | The DAV collection that lists the calendars, address books or file roots of one user |
| Alias | A second root path of the DAV tree that an app declares, such as `/calendar` (section 10.3) |

## 4. tinycld today and the Ferrobase DAV package

tinycld serves DAV from `tinycld/core/server/{caldav,carddav,webdav,davauth,davprefix,davcond,davhooks}` with the Go libraries `go-webdav` (a fork), `go-ical`, `go-vcard` and `golang.org/x/net/webdav`. Each feature package registers a `Source` (`calendar/server/register.go`, `contacts/server/register.go`, `drive/server/register.go`).

| Area | tinycld today | Ferrobase `dav` |
|---|---|---|
| Storage of an object | Fields only; the text is built again from the fields at each read | The raw text, byte-exact, plus index columns |
| What a round trip keeps | Only the mapped fields. Alarms, other attendees, `X-` properties and time zones are lost | Everything the client sent |
| Recurrence | One RRULE text; EXDATE and RECURRENCE-ID exceptions are lost | A series and its exceptions round-trip in one row |
| Time zones | Not kept (no VTIMEZONE) | VTIMEZONE and TZID kept; DST handled in expansion |
| `calendar-query` time range | Not filtered: the server returns the whole collection | Filtered on the server, with recurrence expansion |
| `sync-collection` (RFC 6578) and ctag | No. A client reads the whole collection at each poll | Yes, with exact deletes and moves |
| MKCALENDAR, new address books | No | Yes |
| VTODO | No | Yes |
| Many address books | No (one book for each owner) | Yes |
| Scheduling (RFC 6638), free-busy | No (an "Invitations" view of guests only) | Inbox and outbox, iTIP between users of the server, free-busy |
| WebDAV locks | In memory (`x/net/webdav`) | In memory in the package instance, at most 10 minutes |
| Sign-in | Basic with the account password (bcrypt), dummy hash, IP throttle | Basic with app passwords or the account password, the core throttle, a credential cache |
| App passwords | No | Yes, in the core, also for the later `mail` package |
| Access | A rule check in each backend call, by hand | The act-as-user handle: the app's rules and hooks on each read and write |
| Conformance tests | Unit tests | litmus, CalDAVTester where practical, recorded client flows |

## 5. Owner decisions

The owner made these decisions on 2026-12-17. They are approved. This section records them as given; later sections give the details.

1. **Scope.** A general DAV server that any app maps its collections to. It is proved by a package set of the shape of tinycld in the example app, at tinycld parity: calendar, contacts, files.
2. **Crates.** Use permissive Rust crates where they fit. No AGPL or GPL code. Stalwart and RustiCal are behaviour references only, never a source of code. The findings:
   - `dav-server` 0.12 (Apache-2.0) is the WebDAV base when its `DavFileSystem` and `DavLockSystem` traits fit the files service. It passes litmus for class 1 and 2. Else `dav` has its own RFC 4918 layer with `quick-xml`. The first task of the plan is a litmus spike that decides (section 13.1). The spike of dav-2 decided: `dav-server` is not used, and `dav` has its own layer (section 28).
   - CalDAV and CardDAV have their own protocol layer in `dav`. No permissive crate is complete.
   - `calcard` 0.3.14 (MIT or Apache-2.0, no longer developed) parses, writes and expands iCalendar and vCard 3 and 4. It is vendored, and Ferrobase owns its fixes. `rrule` is the fallback for expansion.
   - `quick-xml` (vendored) reads and writes XML.
   - Each new crate is vendored (`vendor/`).
3. **Features (no cuts).** RFC 4918 class 1 and 2 (LOCK in memory, at most 10 minutes, lost at a restart). RFC 4791 CalDAV with MKCALENDAR, `calendar-query` with real time-range and text filters on the server and recurrence expansion, `calendar-multiget`, `free-busy-query`, VEVENT and VTODO (no VJOURNAL). RFC 6352 CardDAV with many address books, `addressbook-query` and `addressbook-multiget`. RFC 6578 `sync-collection` and ctag. Time zones and recurrence exceptions (EXDATE, RECURRENCE-ID) round-trip. RFC 6638 scheduling on the server: inbox and outbox; iTIP between users of the same server; outside attendees by iMIP when the mail package exists, until then marked "not delivered". `/.well-known/caldav` and `/.well-known/carddav` answer 301. Aliases (`/calendar`, `/drive`) when the app declares them. Not in v1: WebDAV sharing, public links, VJOURNAL.
4. **Sign-in.** HTTP Basic. The password is an app password (a new core auth feature: an `_api_tokens` kind, one for each device, revocable, shown one time) or the account password when the account has no second factor and the org does not require MFA. The tinycld guards apply: a hash check against a dummy hash for an unknown user, a failure throttle with 429, and a refusal of a disabled account and of an account that must change its password. The transport rule of the core applies: an `Authorization` header needs TLS, loopback or a trusted proxy. The `mail` package will use the same core handle.
5. **Access.** DAV acts as the signed-in user. Each read and each write goes through the app's collection rules, hooks and change capture (a new core handle: "act as user"). **General rule:** package database access may skip the access rules when the package has its own access logic, and Ferrobase gives easy APIs for the checks that it needs: `can_read`, `can_write` and `can_create` of a user against a record or a collection, as dry runs of the rules. A resource that the user cannot read answers 404, as in tinycld. A calendar is read-only when the user may not create events in it.
6. **Mapping.** Declarative registries `dav.calendars`, `dav.addressbooks` and `dav.files`. Each entry names the object collection, a parent relation (calendar, address book or folder row), the raw-text column (`.ics`, `.vcf`) or the file field, and the index columns that `dav` fills: `uid`, `summary`, `start`, `end`, `all_day`, `rrule`, `recurrence_end`, `tz`, `component`, `status`, `due`; contact name and email; file name and parent. Owner and member relations give the home sets. Optional JS hooks (as tinycld's `caldavHook` and `webdavHook`) change reads and writes. The data stays in the app's collections, so the web app and the DAV clients see the same rows.
7. **Data and sync.** PUT parses the text and refuses invalid text with a DAV precondition. It checks `If-Match` and `If-None-Match` against the ETag (the hash of the raw text). It writes the raw text and the index through the act-as-user handle. GET returns the stored raw text byte-exact. A row that the web app made with no raw text gets a text built from its index columns. A series and its exceptions live in the `.ics` of one row. A time-range query picks candidates by the index (`start`, `recurrence_end`) and expands only those, with their time zones. The sync token is the change sequence of the collection plus a scope id. Tombstones are kept 30 days (a setting). An older token answers "token invalid", and the client does a full sync again, as RFC 6578 permits. The ctag is the newest sequence. The scheduling inbox is a private table `_dav_inbox` of the package. Free-busy expands the index rows of the calendars that the asker may read.
8. **Errors and limits.** 401 with `WWW-Authenticate: Basic` when there are no credentials. 404 for a resource that is unreadable or missing. 403 for a write that a rule refuses. 412 for a failed `If-Match`. 409 for a missing parent. 507 over quota. 400 or 415 for bad data, with a CalDAV or CardDAV precondition element. Settings: a body limit of 10 MiB for each calendar object or contact; a WebDAV PUT up to the size limit of files, streamed; limits on XML size and depth; PROPFIND with `Depth: infinity` refused (403 `propfind-finite-depth`); at most 1000 instances of recurrence expansion in one query; at most 1000 hrefs in one multiget. A JS hook that fails gives 500 with a logged id, and nothing is written. An inactive package gives 503 `package_inactive`. No process-wide state (shard mode comes later, sub-project 9).
9. **New core features** (in the core; `dav` uses them, and `mail` later): app passwords and the Basic verify handle; the act-as-user handle and the `can_*` checks; a files-service handle for packages (streamed get and put); a change-sequence and tombstone handle for packages.
10. **Testing.** Rust protocol tests for each method and each report, against a test server with the example mapping (ETag, `If-Match`, sync token, recurrence with EXDATE, RECURRENCE-ID, DST and all-day, permissions with a shared read-only calendar and another user's 404, limits, bad input). The litmus WebDAV suite in CI. Apple's CalendarServer CalDAVTester for CalDAV and CardDAV in CI where practical. Recorded request flows of Apple Calendar and Contacts (macOS, iOS), Thunderbird, DAVx5 and Finder, replayed in tests (no real client in a test). A manual check with real clients at the end. Rules: red-first tests, no sleeps and no time bounds except `HANG_GUARD`, no random input, no fixed ports.
11. **Skipped for now.** The client screens wait until tinycld is ported. The core app-password API (create, list, revoke) is in scope; only the screens wait.

## 6. The package

### 6.1 The declaration

| Field | Value |
|---|---|
| `name` | `dav` **[hard]** |
| `crate_name` | `ferrobase-pkg-dav` (`crates/ferrobase-pkg-dav`) |
| Cargo feature | `pkg-dav` of the binary. It is added to `default` (packages-4, section 26: "a product build adds `pkg-mail` and `pkg-dav` to `default` when those packages exist") |
| `version` | The crate version |
| `peer_versions` | None |
| `schema` | None. The package has no public collection |
| `migrations` | `0001_dav.sql`: the private tables |
| `private_tables` | `_dav_inbox` (scheduling messages, section 18), `_dav_props` (dead properties, section 13.5), `_dav_walks` and `_dav_walk_folders` (the durable walk below a DELETE, section 13.2), `_dav_copies` (a COPY of a folder that is not done, section 13.2), `_dav_sync_names` (the name that a user saw for each member of a folder, section 17.2). All six are in `0001_dav.sql` |
| `registries` | `dav.calendars`, `dav.addressbooks`, `dav.files` (data), `dav.hooks` (function). Section 9 |
| `config` | Section 21 |
| `secrets` | None |
| `required` | None (ruling 1) |
| `listeners` | None |
| `top_level_paths` | `/dav`, `/.well-known/caldav`, `/.well-known/carddav` **[hard]** |
| `capabilities` | No `fetch`, no `sql` |
| `has_seed` | `false`. The example packages seed their own rows |

### 6.2 Installed and active

- A Rust package is installed only when the app names it (packages-4, ruling 22). A JS package that gives an entry to a `dav.*` registry must name `dav` in `peerVersions` (packages-4, section 10.4: `registry_not_a_peer`). So the example's `calendar` package installs `dav` at start (packages-4, section 26: a required peer that is an available Rust package is installed with origin `app`).
- `dav` has no required key, so it is active when it is installed (ruling 1). It serves nothing until an entry exists: with no entry, each home is empty.
- An inactive state still exists after a live install (`restart_needed`, packages-4, section 26). Then each DAV path answers 503 `package_inactive`, as the core does today.

## 7. Architecture

### 7.1 Layers

```
HTTP (axum, the core's port)
 └─ top-level dispatch of the core: admit_request (throttle, transport rule)
     └─ dav router (crate ferrobase-pkg-dav)
         ├─ sign-in: the Basic verify handle (core, section 8.1)
         ├─ path resolver: root (/dav or an alias) → principal, home, collection, object
         ├─ WebDAV layer (RFC 4918, class 1 and 2): the own layer on quick-xml (section 13.1)
         ├─ CalDAV and CardDAV layer (own code): reports, MKCALENDAR, extended MKCOL, preconditions
         ├─ sync layer: tokens, ctag, departures (section 17)
         ├─ scheduling layer: inbox, outbox, iTIP (section 18)
         ├─ codecs: calcard (iCalendar, vCard), quick-xml (XML)
         └─ storage adapters over the core handles:
             act-as-user (rows), files (blobs), change sequence (sync), private tables (inbox, props)
```

### 7.2 One request

1. The core's top-level dispatch sees a path below `/dav`, a well-known path or an alias. It runs `admit_request`: the throttle of class R and the transport rule (a request with `Authorization` over plain HTTP from a peer that is not loopback and not a trusted proxy gets 403 `insecure_transport`).
2. The `dav` router reads the `Authorization` header and calls the Basic verify handle. No header gives 401 with the challenge. A refusal gives 401 or 429.
3. The resolver turns the path into a resource. It reads the parent and the object through the act-as-user handle. A row that the user cannot read is "missing": 404.
4. The method handler runs. A write calls the `dav.hooks` entry of the entry's package (when it has one), then writes through the act-as-user handle.
5. The answer is XML (207 Multi-Status), the raw text, a file stream, or an error with a precondition element.

### 7.3 Threads

The core's database calls block the thread (`PackageDb`). `dav` runs each database call in `spawn_blocking`, as `fbtest` does. A file body streams on the async side. A recurrence expansion runs in `spawn_blocking`, because it can be long.

### 7.4 State

- `dav` keeps no `static` value, no global cache and no process-wide lock (master spec, section 12, rule of 2026-12-15).
- The lock table (section 13.4) and the parsed mapping of the current generation (section 9.6) are fields of the package instance. The package instance is a value of the app object (`RustPackages`). In shard mode each org has its own app object, so each org has its own lock table.
- The credential cache of the Basic verify handle (section 8.1) is a field of the core `Auth` value, which is also part of the app object.

## 8. New core features

These are core features. `dav` uses them first, and `mail` uses the first one later. They are built in plan part dav-1 (section 24). Each has tests in the core with the test package `fbtest`, not with `dav`: the core names no package.

### 8.1 App passwords and the Basic verify handle

**App passwords.**

- An app password is a row of `_api_tokens` with `kind = 'app_password'`. The table has the column `kind` today, with the one value `personal`. **[hard]**
- The text is 20 characters of the alphabet `abcdefghjkmnpqrstuvwxyz23456789`, in 5 groups of 4 with `-` (`wq7p-...`), about 98 bits (ruling 10). A person can type it on a phone. It has no id part.
- The server stores only the HMAC-SHA-256 of the text, with a sub-key of the master key (`ferrobase/1/mac/app-password`). A store of a slow hash is not necessary: the text is random.
- A user has at most 50 live app passwords. Each has a `name` (the device, 1 to 100 characters), `scopes` (the protocols: `dav`, `mail`; default both), `created_at`, `last_used_at` (written at most once an hour, as API tokens do) and `revoked_at`. No expiry by default.
- The text is shown one time, in the answer of the create call. It cannot be read again.
- The routes are core routes below `/api/auth/` (next free numbers of 1c's route list): create (a session of kind `user` with a fresh proof, as R30 for API tokens), list (no secret), revoke one, revoke all. A disable of the user, a password reset and the R5 "sign out everywhere" with `appPasswords` revoke them. The control socket and the CLI get `auth app-password list|revoke` for an operator.
- An app password works only through the Basic verify handle. It is never a bearer token of `/api`.

**The Basic verify handle.**

`Auth::verify_basic(name, password, protocol, peer) -> Result<VerifiedUser, BasicRefusal>`. The package gets it through `PackageContext` (a new field, `auth()`), because `PackageContext` has no auth today.

1. The throttle of class A (by the normal form of the name and by the client address) runs first. A blocked key gives `BasicRefusal::Throttled { retry_after }`: the `dav` answer is 429 with `Retry-After`.
2. The name is the sign-in name of `auth.signInWith` (an email or a username, 1c section 5.3). An unknown name runs the check against the dummy hash, so the time is the same.
3. The password is checked against the live app passwords of the user with the protocol in `scopes` (a constant-time compare of each HMAC). A match is a sign-in by app password.
4. Else the password is checked against the account password (Argon2id, the queue of 1c), only when the user has no complete second factor and the org setting `requireMfa` is off.
5. A disabled user, a user who must change the password (a pending step of sign-in other than MFA, when the core has one) and an invited user with no password are refused, after the hash check.
6. Each refusal kind gives the same `BasicRefusal::Invalid` to the package, and the package answers 401. The auth event names the real reason.
7. A success clears the throttle counter of the name and the address, and writes an auth event of kind `basic_signin` (`app_password` or `password`), at most once an hour for each app password or user and protocol.

**The credential cache** (ruling 9). A DAV client sends Basic on each request, often 4 to 8 at once. An Argon2id check for each request would fill the hash queue (32, and 4 for each address) and give 503 `busy`. So the handle keeps, in the `Auth` value:

- a map from HMAC(sub-key `ferrobase/1/mac/basic-cache`, name ‖ 0x00 ‖ password ‖ 0x00 ‖ protocol) to (user id, the user's `_auth_changes` number at the check, the time);
- at most 10,000 entries, the oldest go first; an entry lives 5 minutes;
- a hit is valid only when the user's newest `_auth_changes` number is still the stored one (one indexed read). A password change, a disable, a revoke and a factor change each write `_auth_changes`, so they end the cache entry at once.

The cache holds no password and no hash of a password that is not keyed.

### 8.2 The act-as-user handle and the `can_*` checks

`PackageContext::as_user(user) -> UserData` gives a handle that reads and writes as one user.

- **Reads.** A get by id, and a query (a filter, an order, a limit, the columns) on a collection, with the user's read rule as a filter, as a client query has. A row that the rule hides is absent. The query runs on a reader.
- **Writes.** Insert, update and delete, through the same path as a client write: the create, update and delete rules, the field rules, `guard` and `before` hooks, the writer, `after` hooks and change capture. A write answers the new row, or a refusal with its kind: `Rule` (the rule said no), `Hook { status, code }` (a hook refused), `Conflict` (a unique index), `Validation`, `Busy`, `Storage`.
- **Version check.** A write can carry the `_version` that the caller read. The writer refuses it with `Stale` when the row changed. `dav` uses this to make `If-Match` exact between its read and its write.
- **Batch.** Many writes in one transaction (a COPY of a folder, a scheduling delivery). All or nothing.
- **Checks.** `can_read(collection, id)`, `can_create(collection, row)`, `can_update(collection, id, set)`, `can_delete(collection, id)`. Each is a dry run of the rule with no write. They build on `Database::check` (`crates/ferrobase-data/src/authority.rs`), which exists. The owner's `can_write` is `can_update` and `can_delete`.
- **Full authority.** `PackageContext::system()` gives the same API with no rule (as `ctx.db` of server code). The owner's general rule says when a package may use it: the package has its own access logic for that write, and it uses the `can_*` checks to make it. A comment at each use says what is skipped and why. `dav` uses it at two places only (sections 18.3 and 13.5).

**What a Rust package can address** (ruling 3). Today a package addresses its own collections, the core collections and those of its peers (packages-4, section 7.2). A Rust package cannot name a JS package as a peer. So the act-as-user handle of `dav` can also address each collection that a registry entry of `dav` names, when the package of that entry is the owner of the collection. The package that gave the entry named `dav` as a peer, so it consented. The rule is general: a Rust package can address, through `as_user` and `system`, the collections that the entries of its own registries name, owned by the entry's package.

### 8.3 The files-service handle

`PackageContext::files()` gives the files service (part 1e-2) to a package:

- `put(owner, name, claimed_type, body stream, limit) -> FileRecord`: streams to a temp file with its SHA-256, as `Files::put` does today. `limit` is the smaller of `files.maxUploadMb` and the `maxBytes` of the file field.
- `get(id)` and `open(record, range) -> BlobStream`, with byte ranges.
- `duplicate(record) -> FileRecord`: a new file record of the same blob, with no copy of bytes (for COPY).
- An uploaded file is unattached until a row refers to it, as for a client upload. `dav` writes the row through the act-as-user handle in the next step. A failed row write leaves an unattached file, and the file trim of 1e-2 frees it.
- A full disk or a full store gives `PutError::NoSpace` (new kind). `dav` answers 507.

### 8.4 The change-sequence handle and departures

Each row has `_seq` (the commit number). `_meta.seq` is the newest commit number. `_tombstones` holds deleted rows by (collection, id), with `seq`. The trim removes tombstones older than `--tombstone-retention-days` (default 7) and raises `_meta.horizon`. A tombstone has no parent, so a DAV collection (one calendar) cannot know that a row left it. So the handle adds **departures** (ruling 5) **[hard]**:

- A package declares a **scope column** of a collection: `PackageContext::changes().watch(collection, column, retention)`. `dav` declares the parent column of each object collection of its entries, at each generation.
- One collection can have watches on several scope columns. Each (collection, scope column) is one watch.
- The writer then writes a row of the core table `_departures (collection, scope_column, scope, id, seq, at)` in the same transaction, for each watch, when a row of that collection is deleted (the old scope), or when that scope column changes (the old scope). A row that comes back to a scope stays a normal row: its `_seq` is newer than its departure, and the reader takes the newer.
- `_departures` has the primary key (collection, scope_column, scope, id). A newer departure of the same key replaces the older one.
- The trim keeps a departure of a watch for its retention, and a tombstone of a watched collection for the longest retention of its watches (the `dav` setting `syncRetention`, default 30 days), and at least the core retention. It writes the largest removed `seq` of each watch to `_horizons`, with the primary key (collection, scope_column).
- The handle reads: `newest_seq()`, `changed(collection, scope_column, scope, after_seq, limit)` (live rows of the scope with `_seq` above), `departed(collection, scope_column, scope, after_seq, limit)`, `horizon(collection, scope_column)` and `database_id()`.
- An uninstall of the package that owns the collection deletes its `_departures` and `_horizons` rows, as for `_tombstones` (packages-4, section 26, 4c).
- A restore of a backup gives a new database id (1e-6). A sync token carries the database id, so each old token is invalid after a restore.

### 8.5 Two small additions

- **The call of one package's entry** (ruling 4). `PackagePool::call_registry_of(name, package, input, caller)` calls only the entries of `package`. A DAV write must call the hook of the entry's package, not the hook of each package that gives a `dav.hooks` entry.
- **Shared paths** (ruling 2). A Rust package can claim more top-level paths at each generation, from data of its registries: `RustPackage::claimed_paths(&PackagePool) -> Vec<SharedPath>`. A `SharedPath` has a path and a predicate on the method and the headers. The core checks each claim as it checks a declared path (`path_conflict`: the core prefixes, other packages, overlap). A claim that fails is left out, with the `warn` line `path_claim_refused`, and the other paths serve. On a shared path, a request that passes the predicate goes to the package; another request goes on to the web shell. Section 10.3 gives the predicate of `dav`.

## 9. The mapping registries

### 9.1 The four registries

| Registry | Form | Cardinality | Entries in one bundle | Limit |
|---|---|---|---|---|
| `dav.calendars` | Data | Many | at most 16 | — |
| `dav.addressbooks` | Data | Many | at most 16 | — |
| `dav.files` | Data | Many | at most 16 | — |
| `dav.hooks` | Function | One (one for each package) | 1 | 5 s for each call |

**[hard]**: the registry names and the field names of an entry are a public format that apps write.

### 9.2 `dav.calendars`

```ts
import { registries } from 'ferrobase:server'

registries.provide('dav.calendars', {
    name: 'calendar',                       // the entry name: ^[a-z][a-z0-9-]{0,31}$, unique in the app
    parent: {
        collection: 'calendar/calendars',
        owner: 'owner',                     // relation to users: the owner's home lists it
        members: { collection: 'calendar/members', parent: 'calendar', user: 'user', color: 'color' },
        name: 'name', description: 'description', color: 'color', timezone: 'timezone', order: 'sort',
        deletedAt: 'deleted_at',            // optional: a soft delete hides the row
    },
    objects: {
        collection: 'calendar/events',
        parent: 'calendar',                 // the relation to the parent: the scope column
        raw: 'ics',                         // text: the raw .ics
        mark: 'ics_mark',                   // text: the index mark (section 16.3)
        href: 'dav_name',                   // text: the resource name that the client chose
        deletedAt: 'deleted_at',            // optional
        modified: 'updated',                // optional date: the DTSTAMP of a text that dav builds (dav-2 ruling 22)
        index: {
            uid: 'ical_uid', component: 'kind', summary: 'title', description: 'description',
            location: 'location', start: 'start', end: 'ends', allDay: 'all_day', tz: 'timezone',
            rrule: 'recurrence', recurrenceEnd: 'recurrence_end', status: 'status', due: 'due',
            transp: 'busy_status', organizer: 'organizer_email',
        },
    },
    components: ['VEVENT', 'VTODO'],
    aliases: ['/calendar'],                 // optional: section 10.3
    schedulingDefault: true,                // optional: the default calendar for invitations of the owner
})
```

- One call of `registries.provide` gives one entry (an object, not a list). An app that has two entries calls `provide` two times. The registry takes at most 16 calls in one bundle (plan dav-2, ruling 5).
- `parent.owner` is required. `parent.members` is optional; a member row puts the calendar in the member's home. The rules decide if the member can read it.
- `objects.raw`, `objects.mark`, `objects.href` and `index.uid`, `index.component`, `index.start`, `index.end`, `index.allDay`, `index.recurrenceEnd` are required. The other index keys are optional.
- Types: `start`, `end`, `due` and `recurrenceEnd` are `date` fields (ms since the epoch, UTC). `allDay` is `bool`. `component` is `text` or an `enum` with `VEVENT` and `VTODO`. A text index field gets at most 4,000 characters (a longer value is cut at a character boundary).
- `recurrenceEnd` is null for a series with no end.
- `objects.modified` is an optional `date` field. A text that `dav` builds from the index has its value as `DTSTAMP`.
- A column cannot be named `end`: the schema refuses SQL keywords. So the example maps `index.end` to `ends` (dav-3).

### 9.3 `dav.addressbooks`

```ts
registries.provide('dav.addressbooks', {
    name: 'contacts',
    parent: {
        collection: 'contacts/books',
        owner: 'owner',
        members: { collection: 'contacts/members', parent: 'book', user: 'user' },
        name: 'name', description: 'description', deletedAt: 'deleted_at',
    },
    objects: {
        collection: 'contacts/cards',
        parent: 'book',
        raw: 'vcf',
        mark: 'vcf_mark',
        href: 'dav_name',
        deletedAt: 'deleted_at',            // optional
        modified: 'updated',                // optional date: the REV of a card that dav builds
        index: {
            uid: 'uid', fullName: 'full_name', givenName: 'given_name', familyName: 'family_name',
            email: 'email', phone: 'phone', org: 'org', title: 'title', note: 'note', kind: 'kind',
        },
    },
    versions: ['4.0', '3.0'],               // optional
    aliases: ['/contacts'],                 // optional: section 10.3
})
```

The same shape, and one object for each `provide` call, as in section 9.2: `parent` (the address book row: `owner`, `members`, `name`, `description`, `deletedAt`), `objects` (`collection`, `parent`, `raw` for the `.vcf`, `mark`, `href`, `deletedAt`, `index`). The index keys: `uid` (required), `fullName`, `givenName`, `familyName`, `email` (the first EMAIL), `phone` (the first TEL), `org`, `title`, `note`, `kind` (`individual`, `group`). `versions` is `['3.0', '4.0']` or one of them: the version that `dav` writes when it builds a card from the index (default `4.0`).

### 9.4 `dav.files`

```ts
registries.provide('dav.files', {
    name: 'drive',
    aliases: ['/drive'],                   // optional: section 10.3
    items: {
        collection: 'drive/items',
        parent: 'parent',                  // self relation; empty for a root item
        name: 'name', folder: 'is_folder', file: 'file', owner: 'owner',
        members: { collection: 'drive/shares', item: 'item', user: 'user' },
        deletedAt: 'trashed_at',           // optional: DELETE sets it in place of a delete
        modified: 'updated',               // optional: getlastmodified
    },
})
```

- One call of `registries.provide` gives one entry, as in section 9.2.
- `items.file` is a `file` field. `items.folder` is a `bool`. `items.parent` is a relation to the items collection and the first field of an index. `items.owner` is a relation to `users`. `items.deletedAt` and `items.modified` are `date` fields.
- `items.members` is optional. When it is given, `members.item` is a relation to the items collection, and `members.user` is a relation to `users` and the first field of an index (the resolver reads the shares of one user).
- `aliases` is optional: at most 4, each `/` and one segment of 2 to 32 characters of `a-z`, `0-9` and `-`, not `/dav` (section 10.3).
- A user's file home lists the root rows (empty `parent`) that the user owns, and each row that has a member row for the user and whose parent the user cannot read (a shared root).
- **The staging mark** **[hard]**. A `deletedAt` value of exactly 1 ms after the epoch (`1970-01-01T00:00:00.001Z`) is a DAV staging mark: the row is part of a COPY that is not done (section 13.2). An app does not show such a row in its trash, and it does not let a user clear the mark. `dav` finds the rows of a COPY by the record of its root in `_dav_copies`, never by the value. The example `drive` does both: its Trash list leaves the value out, and its `guard` hook refuses a clear of the mark by a session that is not of the kind `server`.

### 9.5 `dav.hooks`

One function for each package: the registry is `Cardinality::One`, with at most 64 entries in the bundle (dav-2, ruling 6). The input names the kind, the entry and the event. The function runs as a registry call with the caller, so `ctx.as(user)` is the safe path (3c, section 6.5).

- `kind` is the registry of the entry with no `dav.`: `calendars`, `addressbooks` or `files`. `dav` always sends it.

| `event` | When | Input | Result |
|---|---|---|---|
| `beforeWrite` | Before a PUT, MKCALENDAR, MKCOL, PROPPATCH of a mapped property, MOVE, COPY | `kind`, `entry`, `user`, `resource` (parent id, row id or null), `create`, `index` (the parsed index values), `set` (the columns that `dav` will write; no raw text) | `{ ok: true, set?: {…} }` adds columns; `{ refuse: { status: 403 \| 409 \| 507, reason } }` refuses |
| `beforeDelete` | Before a DELETE | `kind`, `entry`, `user`, `resource` | `{ ok: true }` or a refusal |
| `read` | Before `dav` answers a text it built from the index (not a stored raw text) | `kind`, `entry`, `user`, `resource` (the row id), `row` (the row as the user reads it), `index` (its index values) | `{ ok: true, index?: {…} }` changes the values that the text is built from |
| `delivered` | After a scheduling delivery to a user of the server | `kind`, `entry`, `user` (the recipient), `method`, `uid`, `organizer` | `{ ok: true }` |

- A `set` key must be a column of the collection that the write changes, and `dav` must not map it (a hook cannot change the raw text or the index). The write of an object (PUT, MKCOL, COPY, MOVE, PROPPATCH of the `displayname` of a file row) changes the object collection. The write of a parent (MKCALENDAR, the extended MKCOL of a calendar, PROPPATCH of a mapped property of a calendar) changes the parent collection: its `index` is `{}`, its `set` holds parent columns, and a `set` key must be a column of the parent collection that the entry does not map (`HookTarget::Parent`, dav-3). Another key is `dav_hook_failed`: the check fails closed, so a hook that adds an object column to each `beforeWrite` gives 500 at MKCALENDAR.
- A `read` result can have only `index`. Each key is an index key of the entry kind, and its value has the type of that column (a text or null; a date in ms, never null for `start` and `end`; a bool; a component name). Another key or type is `dav_hook_failed` (dav-3).
- A hook that throws, times out or gives a wrong result: the request answers 500 with a body that has an error id, and the log line `dav_hook_failed` has the same id, the package and the event. Nothing is written (owner decision 8). A `delivered` failure is logged and does not undo the delivery.
- The hook runs before the write, not in its transaction (3c: a registry call inside a write transaction is not built). The write then checks the row version (section 8.2), so a change between the hook and the write gives 412 to a client that sent `If-Match`, else the write goes on.

### 9.6 Checks of an entry

- The check function of each data registry checks the JSON shape and the names (3c: `registry_value` refuses the bundle).
- At each generation `dav` checks each entry against the schema: each collection exists and is owned by the entry's package (ruling 3); each field exists and has its type; the scope column has an index whose first column it is; `href` has a unique index on (parent, href); `uid` has an index on (parent, uid). An entry that fails is left out of the generation, with the `error` line `dav_mapping_invalid` (the entry, the field, the reason). Its resources then answer 404 (ruling 19). Two entries of the same `name` in one registry: both are left out.
- The parsed mapping is a value of the package instance for each pool generation. A swap reads it again (`Pool::generation_changed`).

## 10. Paths and discovery

### 10.1 The layout **[hard]**

| Path | Resource |
|---|---|
| `/dav/` | The context root. PROPFIND gives `current-user-principal` |
| `/dav/principals/<user id>/` | The principal: `calendar-home-set`, `addressbook-home-set`, `schedule-inbox-URL`, `schedule-outbox-URL`, `calendar-user-address-set` (`mailto:` the user's email), `displayname` |
| `/dav/cal/<user id>/` | The calendar home: each calendar of each `dav.calendars` entry in the user's home set |
| `/dav/cal/<user id>/<entry>/<parent id>/` | One calendar |
| `/dav/cal/<user id>/<entry>/<parent id>/<href>` | One calendar object |
| `/dav/cal/<user id>/inbox/`, `/outbox/` | The scheduling inbox and outbox |
| `/dav/card/<user id>/` | The address-book home |
| `/dav/card/<user id>/<entry>/<parent id>/<href>` | One contact |
| `/dav/files/<user id>/` | The file home: one folder for each `dav.files` entry |
| `/dav/files/<user id>/<entry>/<name>/<name>/…` | A file or a folder, by names |

- The user id is the id of the signed-in user. A path with another user's id answers 404 (ruling 12).
- A shared calendar or address book is in the home of each member, at a path with the member's user id.
- A calendar object has the `href` name that the client chose at PUT. A row with an empty `href` (made by the web app) has the name `<row id>.ics` (`.vcf` for a contact).
- `entry` is not `inbox` or `outbox` (the entry name check refuses them).

### 10.2 Well-known

`GET`, `PROPFIND` and each other method on `/.well-known/caldav` and `/.well-known/carddav` answer 301 with `Location: /dav/`, with no credential check (RFC 6764, ruling 11). An authenticated PROPFIND on `/dav/` then gives the principal.

### 10.3 Aliases

- An entry can have `aliases: ['/calendar']` (each a top-level path of 1 segment, 2 to 32 characters). An alias is another root of the whole DAV tree: `/calendar/cal/<user id>/…` is `/dav/cal/<user id>/…`. Each href in an answer uses the root that the client used, as in tinycld.
- In Ferrobase, `/calendar/` is also the mount of the client routes of the package `calendar` (packages-4, section 14.1). So an alias is a **shared path** (section 8.5). A request goes to `dav` when its method is not `GET` or `HEAD`, or when it has an `Authorization` header with the scheme `Basic`. Each other request (a browser that opens the page) goes to the web shell (ruling 2).
- A DAV client always sends `PROPFIND` or `OPTIONS` first, or sends Basic, so it reaches `dav`. A client that sends a plain `GET` with no credentials to an alias gets the web page (section 27, risk 3).
- An alias cannot be `/dav`, a core path, a declared path of another package or another alias (`path_claim_refused`).

## 11. Sign-in

- A request with no `Authorization` header gets 401 with `WWW-Authenticate: Basic realm="<pkg.dav.realm>", charset="UTF-8"`. This includes `OPTIONS`, so that a client sends credentials at once.
- A header with another scheme (Bearer) gets 401 with the same challenge.
- A refusal of the verify handle gets 401 with the challenge. A throttle gets 429 with `Retry-After`. A full hash queue gets 503 with `Retry-After` (1c, `busy`).
- The transport rule of `admit_request` runs before `dav` (section 7.2). A Basic password never crosses plain HTTP from a peer that the rule does not allow.
- The user name in Basic is the sign-in name. An app password is not bound to a name other than its user's.
- The cookie and the bearer of the web app are not accepted on DAV paths (a DAV path has no CSRF guard).

## 12. Access

- Each read and each write is a call of the act-as-user handle (section 8.2). `dav` does not repeat a rule.
- **Missing or unreadable.** A parent, an object or a folder that the read rule hides answers 404, the same as a missing one (owner decision 5). A PROPFIND does not list it.
- **Read-only calendar.** A calendar is read-only for a user when `can_create(objects.collection, { parent: P })` is false. Its `current-user-privilege-set` then has `read` only, and a PUT answers 403 with `DAV:need-privileges`. The same holds for an address book and a folder.
- **Privileges.** `current-user-privilege-set` comes from the `can_*` checks: `read`, `write-content` (`can_update` of the object, or `can_create` in the parent), `bind` (`can_create`), `unbind` (`can_delete`), `write-properties` (`can_update` of the parent), `read-current-user-privilege-set`. `dav` gives no `DAV:acl` (no ACL changes). For a calendar object (and so for its LOCK) `unbind` runs the rule as DELETE does (the update of `deletedAt` and `href`, or the delete). `write-content` runs the update rule with the calendar and the href that a PUT writes; the new text, its mark and the index columns are not known before the PUT, so the rule sees their stored values. A rule that reads them can refuse a PUT that the probe passed: the PUT runs the rule again.
- **A refused write.** A rule refusal gives 403 with `DAV:need-privileges`. A hook refusal gives the hook's status (403, 409 or 507).
- **Soft delete.** A row with `deletedAt` set is treated as missing.

## 13. WebDAV

### 13.1 The base layer and the spike

- The first task of dav-2 was a spike. It put a `DavFileSystem` of `dav-server` 0.12 on an in-memory store, with an in-memory `DavLockSystem`, and ran litmus (basic, copymove, props, locks, http).
- The spike decides by these tests: (a) litmus passes with no failure in the five groups; (b) a PUT streams to the files service with no full copy in memory; (c) each PROPFIND of a calendar or an address book can go to the CalDAV layer, so that the two layers share one set of property and precondition code; (d) the trait gives the user of the request to each call. When all four hold, `dav-server` is the base, vendored. Else `dav` has its own RFC 4918 layer with `quick-xml`, and the spike's tests stay as the tests of that layer.
- The decision (2026-12-19): test (c) fails, so `dav-server` is not used. `dav` has its own RFC 4918 layer on `quick-xml`. Section 28 has the evidence.

### 13.2 Methods

| Method | Behaviour |
|---|---|
| `OPTIONS` | `DAV: 1, 2, 3, calendar-access, addressbook, calendar-auto-schedule, extended-mkcol`; `Allow` for the resource |
| `PROPFIND` | Depth 0 and 1. `Depth: infinity` gives 403 with `DAV:propfind-finite-depth`. No `Depth` header means `infinity` (RFC 4918), so it gets 403 too. `allprop`, `propname`, `prop` |
| `PROPPATCH` | Mapped properties (`displayname`, `calendar-description`, `calendar-color`, `calendar-order`, `calendar-timezone`) write the parent row. Other properties are dead properties (section 13.5). All or nothing (RFC 4918) |
| `GET`, `HEAD` | A file: the blob stream, with `Range`. A calendar object or a contact: the text (section 16) |
| `PUT` | A file: streamed to the files service, then the row. A calendar object or a contact: section 16.1 |
| `DELETE` | A row: delete through the handle, or set `deletedAt`. A folder of any size: the request writes the folder row only and answers 204; a durable walk does the rows below it (see below the table). No size limit |
| `MKCOL` | A folder. Extended MKCOL (RFC 5689) with `resourcetype` `addressbook` makes an address book; with `calendar`, a calendar |
| `MKCALENDAR` | A calendar row in the user's home, with its properties |
| `COPY` | A file: a new row with a `duplicate_for` of the blob (the copier owns the new file row; one blob). A folder with `Depth: 0`: the folder row only. A folder: its tree, in steps, with no size limit; the answer comes when the copy is complete (see below the table). A calendar object or a contact: a new row in the target parent of the same entry |
| `MOVE` | Changes the parent and the name of a row, with the row version. Between two calendars (or two address books) of the same entry, it changes the scope column. Between entries: 502 `dav_cross_entry`. To another host: 502 `dav_cross_host` (RFC 4918). A MOVE of a folder into itself or below itself: 403 `dav_into_itself` |
| `LOCK`, `UNLOCK` | Section 13.4 |
| `REPORT` | `sync-collection` (each kind), CalDAV and CardDAV reports, `expand-property` (RFC 3253, for the principal), `principal-property-search` (RFC 3744, for the users that the asker may read) |
| `POST` | Only on the outbox (section 18) |

**A DELETE of a folder** (dav-2). The request writes the folder row as the user, with its version, and answers 204. The work below it is durable: `dav` records the walk in `_dav_walks` and `_dav_walk_folders` in the same transaction, and `start` resumes each walk that is not done.

- With `deletedAt`: the request sets it on the folder row. The walk sets the same value on each row below, as the deleting user, in steps of at most 50 rows. It skips a row that already has a mark, so an app job that marks the same tree does no harm.
- With no `deletedAt`: the request deletes the folder row. When the parent relation has `onDelete: 'cascade'`, the schema deletes the rows below. Else the walk deletes them, deepest first, so the folder shows until the walk ends.
- A step that fails runs again one row at a time. A row that is gone is skipped. A stale row is read again one time. A row that a rule or a hook refuses gets one `dav_walk_row_failed` log line (no row value) and is skipped. A busy store is tried again; then the walk waits for the next start. The walk always ends.
- A row that the user cannot change stays unmarked or present. The dead properties of each row that the walk marks or deletes are deleted. The daily trim removes the properties of rows that a cascade deleted.

**A COPY of a folder** (dav-2). The request copies the tree in steps (each one commit, well below the commit limit) and answers 201 or 204 when all steps are done. `_dav_copies` records each COPY that is not done.

- With `deletedAt`: each new row has the staging mark (section 9.4) until the copy is complete. A last pass clears the mark, the root first and then each folder down the tree, so for a short time the root shows while rows below it are still hidden.
- With no `deletedAt`: each row shows when its step commits.
- A COPY that fails, and a COPY that a stop cut before its last pass, are rolled back at once or at the next start: the walk deletes only the rows that still have the staging mark of this COPY, deepest first. A row that lost the mark (a user restored it), and each row below it, stays. A COPY that a stop cut in its last pass ends that pass at the next start.
- Each new row is the copying user's. The user's dead properties of each copied row go with it.

**A MOVE** (dav-2). `dav` runs its own MOVEs one at a time in each instance, and checks the folders above the target by id under that gate (at most `maxTreeItems`). A web MOVE that makes a loop at the same time is the app's to prevent: no core API reads an app collection inside a user write.

### 13.3 Names and conflicts

- A file name follows the name check of the files service (`check_name`). Another name gives 400.
- Two rows with the same name in one folder (the web app can make them): the second in id order is shown as `<stem> (<last 6 characters of id>).<ext>` (ruling 18). A PUT, MKCOL, COPY or MOVE to a name that exists follows RFC 4918 (`Overwrite`, 412, 405).
- A parent that does not exist gives 409.

### 13.4 Locks

- Exclusive and shared write locks, depth 0 and infinity, RFC 4918 class 2.
- The lock table is a field of the package instance (section 7.4). It is not stored. A restart loses each lock (owner decision 3).
- A timeout is at most `lockMaxDuration` (default 10 minutes). A longer or `Infinite` request gets that maximum. A refresh restarts it.
- A LOCK on a name that does not exist makes an empty file row (a lock-null resource of RFC 4918, section 7.3).
- A locked resource refuses a write that has no matching `If` header: 423 with `DAV:lock-token-submitted`.
- A lock binds only DAV clients. The web app and server code do not see it.
- The table has at most `maxLocks` locks (10,000); a LOCK above it gives 503 `dav_locks_full`. One user has at most `maxLocksPerUser` locks (100); a LOCK above it gives 503 `dav_user_locks_full` (dav-2).
- **Locks bind rows, not paths** (dav-2). A lock is keyed by its row. A lock on the root folder of an entry is keyed by the entry and the owner of the rows. At LOCK time, `dav` stores the chain of the folders above the row (ids only, read with full authority, at most `maxTreeItems`; past it the LOCK is 503 `dav_lock_walk_too_large` for that user only). A write checks the locks of its target row, of each folder above it, and (for a deep target) each lock whose stored chain holds the target. So a lock also binds the paths of another user's share roots to the same rows. When the lock check of a write must read more than `maxTreeItems` folders, the write is also 503 `dav_lock_walk_too_large`.
- **Tokens.** An exclusive lock needs its own token in the `If` header. For shared locks, one token of a lock that covers the target and that the same user holds is enough (RFC 4918 section 6.2).
- **MOVE and DELETE.** A MOVE drops each lock whose root is in the moved tree (RFC 4918 section 7.5). A DELETE of a folder sees each lock below it, and drops the locks of the deleted tree. A web move does not update a stored chain: until the lock ends, a lock below a folder that the web app moved may not bind a deep DELETE.
- A DELETE, COPY or MOVE has no size limit (section 13.2). Their lock checks read no rows below the target: they use the stored chains.

### 13.5 Dead properties

- `_dav_props (user, resource, name, value, updated_at)`, primary key (user, resource, name). `resource` is the entry and the row id (or the parent id). **[hard]**
- At most 64 properties for each resource and 4 KiB for each value (its `xml:lang` included), and 1 KiB for each stored name (dav-2). Above it: 507 with `DAV:insufficient-storage` in the property's status.
- A value keeps the attributes of its child elements (each prefix declared) and the `xml:lang` of the property element. Other attributes on the property element itself are not kept (RFC 4918 section 4.3 names `xml:lang` only) (dav-2).
- The properties are private to the user who set them (Apple sets many view properties).
- A delete of a row deletes its properties when `dav` makes the delete. A row that the web app deletes leaves rows in `_dav_props`; a daily trim of `dav` removes the rows whose resource is gone. This trim uses `system()` with its own logic: it reads only ids (section 8.2). The first trim runs 1 hour after the start, then one each 24 hours. The same trim removes the rows of a deleted user, and the rows of `_dav_sync_names` that no valid token can need (dav-2).

## 14. CalDAV

### 14.1 Collections and properties

- A calendar has `resourcetype` `collection` and `calendar`, `supported-calendar-component-set` (the entry's `components`), `supported-calendar-data` (`text/calendar` 2.0), `max-resource-size` (`maxObjectBytes`), `max-instances` (`maxSeriesInstances`), `min-date-time` and `max-date-time` (years 1900 and 2100), `getctag` (CalendarServer), `sync-token`, `calendar-timezone`, `schedule-calendar-transp`, `displayname`, `calendar-color`, `calendar-order` (Apple).
- The home gives `schedule-default-calendar-URL`: the first calendar of the user with `schedulingDefault`, else the first that the user owns.

### 14.2 Reports

| Report | Behaviour |
|---|---|
| `calendar-query` | Section 14.3 |
| `calendar-multiget` | At most `maxMultigetHrefs` hrefs (above: 403 with `DAV:number-of-matches-within-limits`). An href that is missing or unreadable gives 404 in its `response` |
| `free-busy-query` | Section 18.5 |
| `sync-collection` | Section 17 |

### 14.3 `calendar-query`

1. **Candidates by the index.** For a `time-range` on a component: rows of the scope with `index.start < range end` and (`index.recurrenceEnd` is null or `index.recurrenceEnd > range start`), and the component. For a row with no `end`, the end is the start (or start plus one day for all-day), as RFC 4791 section 9.9 says.
2. **Exact test.** For each candidate, `dav` parses the raw text and tests the full filter of RFC 4791 section 9.7: `comp-filter`, `prop-filter`, `param-filter`, `text-match` (with the `i;ascii-casemap` and `i;unicode-casemap` collations, `negate-condition`), `is-not-defined`, `time-range` on components and on properties (VALARM triggers included).
3. **Expansion.** A recurring candidate is expanded with its RRULE, RDATE, EXDATE and its RECURRENCE-ID overrides, in its time zones, for the range only. An instance matches when it overlaps the range.
4. **Answer.** `calendar-data` with the requested parts. With `<C:expand>`, the answer has one component for each instance, in UTC (RFC 4791 section 9.6.5). With `<C:limit-recurrence-set>`, the master and the overrides in the range.
5. **Cap.** The count of instances that one query expands is at most `maxExpandInstances`. Above it: 507 with `DAV:number-of-matches-within-limits` (ruling 15).

A query with no `time-range` tests each row of the scope, in pages of 500 rows, with no expansion.

### 14.4 PUT of a calendar object

The steps of section 16.1, and these preconditions (RFC 4791 section 5.3.2.1):

| Precondition | Status |
|---|---|
| `supported-calendar-data` (the type is not `text/calendar`) | 415 |
| `valid-calendar-data` (the text does not parse) | 400 |
| `valid-calendar-object-resource` (more than one UID, a METHOD property, components of two kinds) | 400 |
| `supported-calendar-component` (a component that the entry does not support, or VJOURNAL) | 403 |
| `no-uid-conflict` (another object of the scope has the UID), with the href of that object | 409 |
| `max-resource-size` | 413 |
| `min-date-time`, `max-date-time` | 403 |
| `max-instances` (a series with a COUNT above `maxSeriesInstances`; a series with no end is permitted) | 403 |

### 14.5 Time zones

- A TZID that the text defines with VTIMEZONE uses that definition. A TZID with no VTIMEZONE uses the IANA zone of the same name (the zone data of the vendored `calcard`, or `chrono-tz`). An unknown TZID with no VTIMEZONE gives 400 `valid-calendar-data`.
- A floating time (no TZID, no `Z`) is put in the index with the calendar's `timezone` column, else UTC (ruling 16). The raw text keeps it floating.
- An all-day event is indexed from 00:00 UTC of its first day to 00:00 UTC of the day after its last day. `allDay` is true.
- `index.tz` is the TZID of DTSTART, or empty.

### 14.6 VTODO

- A VTODO is indexed with `start` = DTSTART, else DUE, else CREATED, else 0; `end` = DUE, else DTSTART plus DURATION, else `start`; `due` = DUE; `status` = STATUS (`NEEDS-ACTION`, `COMPLETED`, `IN-PROCESS`, `CANCELLED`).
- A VTODO matches a `time-range` by the VTODO table of RFC 4791 section 9.9, not by its index columns. A VTODO with no DTSTART and no DUE uses the rows of COMPLETED and CREATED of that table. Only a VTODO that also has no COMPLETED and no CREATED matches each `time-range` (dav-3, controller ruling of Task 7).

## 15. CardDAV

- An address book has `resourcetype` `collection` and `addressbook`, `supported-address-data` (vCard 3.0 and 4.0), `max-resource-size`, `getctag`, `sync-token`, `displayname`, `addressbook-description`.
- `addressbook-query` tests the full filter of RFC 6352 section 10.5 (`prop-filter`, `param-filter`, `text-match` with `equals`, `contains`, `starts-with`, `ends-with`, the collations, `test="anyof|allof"`). The index columns (`fullName`, `email`, `phone`) pick candidates when the filter has a `text-match` on them; else the rows of the scope are tested in pages of 500.
- `addressbook-multiget`: as `calendar-multiget`, with the same cap.
- `address-data` returns the stored text, or the requested properties only. A request for another vCard version than the stored one converts the text (calcard writes 3.0 and 4.0).
- PUT preconditions: `supported-address-data` (415), `valid-address-data` (400), `no-uid-conflict` (409 with the href), `max-resource-size` (413).
- A group card (`KIND:group` in 4.0, `X-ADDRESSBOOKSERVER-KIND:group` from Apple in 3.0) is a normal contact with `index.kind = 'group'`. Its members stay in the raw text.

## 16. Data

### 16.1 PUT of a calendar object or a contact

1. Read the body, at most `maxObjectBytes`. More gives 413.
2. Parse it with calcard. Refuse a bad text with the precondition of section 14.4 or 15.
3. Resolve the target: the parent by path (404 when missing or unreadable; 403 when the user cannot create in it), and the row by (parent, `href`).
4. Check `If-Match` and `If-None-Match` against the current ETag of the row (section 16.4). `If-None-Match: *` on a row that exists, or `If-Match` with another ETag: 412.
5. Check the UID in the scope (`no-uid-conflict`).
6. Compute the index from the text, and the index mark.
7. Call the `beforeWrite` hook of the entry's package.
8. Write `raw`, `mark`, `href`, the index columns and the hook's `set` through the act-as-user handle, with the row version of step 3. A `Stale` answer gives 412 when the client sent `If-Match`, else `dav` goes again from step 3 one time, then 409.
9. Answer 201 (new) or 204, with `ETag`. `dav` sends `ETag` only when the stored text is the text that the client sent, byte for byte (RFC 4791 section 5.3.4). It always is, because `dav` stores the raw text.

### 16.2 GET

- A row whose `raw` is not empty and whose index mark is the mark of its current index columns: the raw text, byte-exact.
- A row with an empty `raw` (the web app made it): a text that `dav` builds from the index columns, after the `read` hook (section 9.5). The build is deterministic: the same columns give the same bytes. `DTSTAMP` is the row's `updated` time (or `_version` time), `PRODID` is fixed, the property order is fixed (ruling 20). The text is not stored at a read: a read writes nothing. A later DAV PUT stores the client's text.

### 16.3 Edits by the web app: the index mark

The web app writes the index columns (a title, a start), not the raw text. Then the raw text is old. The index mark finds this (ruling 6):

- At each DAV write, `mark` is the SHA-256 (hex, first 32 characters) of the canonical JSON of the index columns that the write stores.
- At a read, `dav` computes the mark of the current index columns. When it differs, the web app changed the row after the last DAV write. `dav` then **merges**: it parses the raw text, sets the master component's properties from the changed columns (SUMMARY, DESCRIPTION, LOCATION, DTSTART, DTEND, all-day form, RRULE, STATUS, DUE, TRANSP; for a contact FN, N, the first EMAIL, the first TEL, ORG, TITLE, NOTE), keeps each other property and each exception, and writes the text again.
- The merged text is the answer and the base of the ETag. It is not stored at the read. The next DAV write stores the client's text.
- A web change of `rrule` that removes the recurrence also removes the overrides from the merged text, because they no longer belong to a series.
- The app does not need to know the mark: a web write that does not change an index column leaves the raw text valid.

### 16.4 ETags

- A calendar object or a contact: `"<first 32 hex characters of the SHA-256 of the answer text>"`, a strong ETag. For a stored raw text it is the hash of the raw text (owner decision 7). For a built or merged text it is the hash of that text.
- A file: `"<first 32 hex characters of the SHA-256 of the blob>"` (128 bits), from the hash of the files service (dav-2). The full hash made an `If` header too long for litmus, which has a buffer of 200 bytes. GET, HEAD, PUT, `getetag`, `If-Match` and the `If` header all use this form.
- A collection: no ETag; it has `getctag` and `sync-token`.

### 16.5 Index columns and the web app

- `dav` fills the index columns at each DAV write. The web app reads them for its lists, and its queries use them.
- `index.rrule` holds the RRULE text of the master (`FREQ=WEEKLY;BYDAY=TU`). `index.recurrenceEnd` is the end of the last instance, or null when the series has no end. `dav` computes it at the write, with the expansion cap of `maxSeriesInstances` for COUNT.
- For a series, `start` and `end` are those of the first instance.

## 17. Sync

### 17.1 The token **[hard]**

`urn:ferrobase:dav:sync:<database id>:<entry>:<scope id>:<seq>` (ruling 21). `seq` is a commit number of `_meta.seq`. For the home and the file folders, `<scope id>` is the folder id or `home`.

### 17.2 `sync-collection`

- `sync-level` 1 only. `infinite` gives 403 with `DAV:sync-traversal-supported`. A file folder supports `sync-collection` at level 1 too.
- No token: the answer lists each member, and the new token is as in the last item of this list.
- A token: `dav` checks it. A token of another database, entry or scope, a malformed token, a `seq` below `horizon(collection, scope_column)`, or a `seq` above `newest_seq()`: 403 with `DAV:valid-sync-token`. A token at the horizon is valid: each departure above the horizon is kept, so it misses nothing (dav-2). The client then does a full sync (RFC 6578 section 3.2).
- A first sync (no token) of a folder with more than `maxTreeItems` members: 507 with `DAV:number-of-matches-within-limits` and no token. The client can list the folder with PROPFIND (RFC 6578 section 3.8) (dav-2).
- The href of a departed member is the name that `dav` gave that user for it in an earlier answer, kept in `_dav_sync_names`, so no hidden row is read. The answers that keep names are a `sync-collection` answer and each listing: a PROPFIND with `Depth: 1` of a folder, a calendar or an address book, a `calendar-query`, an `addressbook-query` and a multiget. So a member whose name the client learned by PROPFIND also gets a 404 for its departure (dav-4 Task 4b fix round 1, I3). A listing writes only the names that the table does not keep; a second listing of the same members writes nothing. The listing never waits for the write and never fails for it (fix round 2): the write runs in a task after the listing made its answer, at most one task for each collection and 64 in all. A listing that finds its collection or the bound busy keeps no names, with a warn log `dav_listed_names_dropped`; a later listing gives them again. When the write cannot run (a busy writer, the read-only mode, a fault of the storage), the task ends with a warn log `dav_listed_names_not_kept`. Until the task ends, a delete of a listed member moves the ctag only as for a member that the user never got.
- A valid token: the members with `_seq > seq` (`changed`), and a 404 `response` for each departure with `seq > seq` (`departed`). A member that a departure and a newer row both name is changed, not gone. A member that the user can no longer read (a rule change) is reported as gone: `dav` reads the changed rows through the act-as-user handle, and each departed or hidden id is a 404.
- `DAV:limit` with `nresults` gives a partial answer with 507 for the request URI (RFC 6578 section 3.6). `dav` also limits one answer to 1000 changes in this way. Only the changes that the user sees (17.3) count to the limit. When a page of changes has too few of them, `dav` reads the next page in the same request, to at most `maxTreeItems` changes (dav-4 Task 4b fix round 1, I1).
- The new token of an answer that is not cut has the number of the user's `sync-token` property (17.3), read after the answer, but never above the `newest_seq()` that `dav` read before the change read (so a commit during the read is reported again at the next sync, never lost). A client that compares the property with the token of its last sync is then done. A cut answer has the number of the commit of its last change that the user sees, also for a cut of the bytes (dav-3 ruling T9c-A), so its token tells nothing of the other changes. Past the bound of `maxTreeItems` changes with no change that the user sees, the token is the number of the last change read: the user then learns that at least `maxTreeItems` hidden changes came (dav-4 Task 4b and its fix round 1, I1).

### 17.3 The ctag

The `getctag` of a file folder, a calendar and an address book is computed as the user (dav-4 Task 4b). It is the largest of: the newest change of the scope that the user sees, the `_seq` of the parent row, and the horizon of the scope. A change is a row of the scope (its `_seq`) or a departure (its `seq`). The user sees a change when its id has a name for the user in `_dav_sync_names` (the user got the member from a sync or a listing, 17.2: a later change of the row, also a change that hides it, and its departure are changes for the user), or when it is a row of the scope that the user reads now (the read rule as the user, and for an object with no stored text its `read` hook; a failed hook does not hide the row). The changes are read with full authority, ids and numbers only, from the newest down in windows of sequence numbers that grow twice at each step, to at most `maxTreeItems` numbers; each window is checked as the user in groups of 50 ids, and the first change that the user sees ends the read. Usually that is one window and one group. The bounds (dav-4 Task 4b fix round 1, I2 and M2):

- At most `maxTreeItems` changes are checked. A window read stops when the window holds more changes than are left to check; the read then starts again with a window of one commit. At most four times `maxTreeItems` changes are read in all.
- At most 50 rows are refused by a `read` hook in one request. This is a work bound: a row that is checked and refused is hidden, and a row past the bound is not checked and never counts as seen or as hidden. The ctag search counts the checked rows only: when it gets to the bound with no seen row, it ends with the value 0. A sync page ends at the end of the last commit that it checked whole: 207, the token of that commit and the 507 truncation marker, so the client asks again and gets further. The first commit of a sync page is always checked whole, past the bound, when it has at most `maxTreeItems` changes. A first sync also checks whole each row at or below the horizon, because it gives them in one page. A `PROPFIND` with `Depth: 1` keeps the name of a listed object row with no stored text only when its `read` hook passes it; the name task checks at most 50 refusals and does not keep the rest (warn log `dav_listed_names_unchecked`) (fix round 5). When the property is below the token of the request, a whole answer has the token of its last change, so the next sync gets further. Only when the first commit has more than `maxTreeItems` changes and passes the bound is the sync 503 `busy` with `Retry-After: 30` and the warn log `dav_sync_hook_bound` (fix rounds 3 and 4).

Past a bound the newest change that the user sees counts as 0, and the parent row and the horizon give the value. So a drop of the value shows the user that at least `maxTreeItems` changes (or 50 refused rows) that the user does not see are on top of the scope; it gives no id, name or content.

The horizon is in the ctag because after a change with no sequence number (a migration, an uninstall), the rows keep their old `_seq`; only the number of the database and the horizon move. A trim that raises the horizon also changes the ctag; the cost is one extra sync REPORT for each client. The horizon is one number for the whole collection (`horizon(collection, scope_column)`), not for one scope: after a trim it can be the number of an old departure of a row that the user cannot read, also in another scope. The ctag then shows that number. It is older than `syncRetention` and gives no id (dav-4 Task 4b fix round 1, M3). The value is opaque: `"<database id>-<seq>"`.

The `sync-token` property is the token (17.1) of the same `seq`. A sync from it lists each change that the user sees after it, because each such change gets a higher commit number. A change of a row that the user cannot read and never got from a sync or a listing, and its departure, moves neither value. Limits:

- A user who never syncs and never lists the collection has no names, so a delete or a move out of a row that is not the newest change that the user sees does not move that user's ctag. A client that uses only `getctag` lists the collection with PROPFIND `Depth: 1`, and that listing keeps the names (17.2), so for such a client a delete moves the ctag.
- A row that the user got from a sync or a listing and can no longer read moves the user's values when it changes again, but gives no name, id or content.
- A row that becomes readable through a change of another row (for example a new share) keeps its `_seq`: the values do not move for it, and a sync from an older token does not list it, as before this rule.

### 17.4 Retention

- `syncRetention` (default 30 days) is the retention that `dav` asks for at `watch` (section 8.4). A client that did not sync for longer gets `valid-sync-token` and does a full sync.
- A change of the setting applies at a restart, as each setting does.

## 18. Scheduling

### 18.1 What the server does

`dav` is a scheduling server of RFC 6638 (implicit scheduling, `calendar-auto-schedule`).

- An organizer PUTs or deletes an object with ATTENDEE properties. `dav` sends iTIP messages (RFC 5546): REQUEST at a create or a change, CANCEL at a delete or when an attendee is removed.
- An attendee PUTs a change of its own PARTSTAT. `dav` sends a REPLY to the organizer.
- A client can also POST a VFREEBUSY request to the outbox (section 18.5).
- `SCHEDULE-AGENT=CLIENT` on an ATTENDEE turns server scheduling off for it (RFC 6638 section 7.1). `SCHEDULE-FORCE-SEND` is honoured.

### 18.2 Who is a user of the server

A calendar user address `mailto:<email>` is a user of the server when a user has that email (case-insensitive, the normal form of 1c). Each other address is outside.

### 18.3 Delivery to a user of the server

- A message goes to the recipient's inbox: a row of `_dav_inbox (id, user, uid, method, sequence, organizer, body, created_at)`. **[hard]** The inbox is private to its user; no rule is needed, because only `dav` reads it, and only for that user.
- The inbox collection lists these rows as calendar objects. A client reads them, puts the event into a calendar with a normal PUT, and DELETEs the inbox row.
- A REPLY also updates the organizer's copy: `dav` sets the PARTSTAT (and SCHEDULE-STATUS) of that attendee in the organizer's raw text, and writes the row. This write uses `system()` (ruling 14): the attendee cannot write the organizer's row by the rules. The own logic of `dav` is: the replying user's email is an ATTENDEE of the organizer's object with the same UID, and the write changes only that ATTENDEE's PARTSTAT and SCHEDULE-STATUS. A comment at the call says so.
- After each delivery, `dav` calls the `delivered` hook of each package that has a `dav.calendars` entry in the recipient's home, so the app can show the invitation in its own screens.
- The schedule tag (`Schedule-Tag`, RFC 6638 section 3.2) is the ETag of the object at its last scheduling change. `If-Schedule-Tag-Match` is checked as `If-Match`.

### 18.4 Outside attendees

- When the `mail` package exists, `dav` sends the iTIP message by iMIP through a registry or a handle that the mail spec names. The mail spec decides that interface; `dav` then gets it as an optional peer.
- Until then each outside ATTENDEE gets `SCHEDULE-STATUS=5.1` ("could not complete delivery") in the organizer's copy, and the `schedule-response` of the request says the same (owner decision 3). The `info` line `dav_imip_unavailable` is written once for each start.

### 18.5 Free-busy

- `free-busy-query` REPORT on a calendar (RFC 4791 section 7.10) and a VFREEBUSY POST to the outbox (RFC 6638 section 5) both expand the index rows in the range.
- Only calendars that the asker may read count (owner decision 7). For a POST about another user, those are the calendars of that user's home that the asker may read. When the asker may read none of them, the answer is an empty VFREEBUSY with status 2.0, so the answer does not say if the user exists (ruling 23).
- An event with `TRANSP:TRANSPARENT` or `STATUS:CANCELLED` is not busy. `STATUS:TENTATIVE` is `BUSY-TENTATIVE`.
- The expansion cap of section 14.3 applies.

## 19. Hooks of the app on its collections

The writes of `dav` go through the act-as-user handle, so the app's own collection hooks (`guard`, `before`, `after`) run on each DAV write, as on a web write. A hook that refuses gives its status through the handle (section 12). `dav.hooks` (section 9.5) is only for DAV-specific changes: a refusal with a DAV reason, extra columns, the build of a text, a delivery.

## 20. Errors and limits

### 20.1 Status codes

| Status | When |
|---|---|
| 301 | A well-known path (section 10.2) |
| 400 | Bad text (`valid-calendar-data`, `valid-calendar-object-resource`, `valid-address-data`), bad XML, a bad name, an XML body over `maxXmlBytes` or deeper than `maxXmlDepth` |
| 401 | No credentials, another scheme, or a refused sign-in; always with `WWW-Authenticate: Basic` |
| 403 | A write that a rule or a hook refuses (`DAV:need-privileges`); `propfind-finite-depth`; `valid-sync-token`; `sync-traversal-supported`; `supported-calendar-component`; `min-date-time`, `max-date-time`, `max-instances`; a multiget over the cap; `insecure_transport` (core); a COPY or MOVE onto itself or below itself (`dav_same_target`, `dav_into_itself`); an `UNLOCK` of another user's lock (`dav_lock_not_owned`) |
| 404 | A resource that is missing or that the user cannot read; another user's path |
| 405 | MKCOL on a resource that exists; PUT on a collection |
| 409 | A missing parent; `no-uid-conflict`; a second `Stale` (section 16.1); a write to a name that the server made for a duplicate (`dav_name_shown`) |
| 412 | A failed `If-Match`, `If-None-Match`, `If-Schedule-Tag-Match` or `If` header; `Overwrite: F` on a target that exists |
| 413 | A body over `maxObjectBytes` (`max-resource-size`), or over the files limit |
| 415 | `supported-calendar-data`, `supported-address-data`; a MKCOL with a body that is not an extended MKCOL body (`dav_mkcol_body`) |
| 416 | A `Range` past the end of a file |
| 423 | A locked resource (`DAV:lock-token-submitted`) |
| 429 | The sign-in throttle |
| 500 | A failing `dav.hooks` call, with an error id (owner decision 8); an internal fault |
| 502 | COPY or MOVE to another host or another entry |
| 503 | `package_inactive` (core); the hash queue is full (`busy`); `dav_locks_full`; `dav_user_locks_full`; `dav_lock_walk_too_large` |
| 507 | `PutError::NoSpace`; a hook that refuses with 507 (an app quota); a query over the expansion cap or over the sync limit; a first sync of a folder with more than `maxTreeItems` members (`dav_sync_too_large`); a dead property over its limits |

The core has no quota. "507 over quota" (owner decision 8) is the hook path: the app knows its quota, and its `beforeWrite` hook refuses with 507.

### 20.2 Error bodies

A DAV error body is `<D:error xmlns:D="DAV:">` with the precondition element (RFC 4918 section 16), and a Ferrobase element `<F:code xmlns:F="urn:ferrobase:dav">` with the code. A 500 has `<F:error-id>`. The text of a refusal never holds a value of another user's row.

### 20.3 Codes

| Code | Where |
|---|---|
| `dav_hook_failed` | 500 and an `error` log line, with the error id, the package and the event |
| `dav_hook_refused` | The status of the hook, with its reason |
| `dav_mapping_invalid` | An `error` log line at a generation (section 9.6) |
| `dav_locks_full` | 503: the lock table has `maxLocks` locks |
| `dav_user_locks_full` | 503: the user has `maxLocksPerUser` locks (dav-2) |
| `dav_lock_walk_too_large` | 503: a LOCK, or a write whose lock check reads more than `maxTreeItems` folders (dav-2) |
| `dav_lock_conflict` | 423 with `DAV:no-conflicting-lock`: a LOCK that a held lock refuses (dav-2) |
| `dav_locked` | 423 with `DAV:lock-token-submitted`: a write with no token of a lock that binds it (dav-2) |
| `dav_lock_not_owned` | 403: an `UNLOCK` of another user's lock (dav-2) |
| `dav_lock_token_mismatch` | 409 with `DAV:lock-token-matches-request-uri` (dav-2) |
| `dav_lock_no_token`, `dav_lock_token_missing` | 400: a LOCK refresh with no `If` token, an `UNLOCK` with no `Lock-Token` (dav-2) |
| `dav_lock_owner_too_large`, `dav_not_lockable` | 400 for a lock owner that is too long; 405 for a resource that cannot be locked (dav-2) |
| `dav_cross_entry` | 502 |
| `dav_cross_host` | 502: a `Destination` of another host (dav-2) |
| `dav_same_target`, `dav_into_itself` | 403: a COPY or MOVE onto the source, or a folder into itself or below itself (dav-2) |
| `dav_bad_destination`, `dav_bad_depth`, `dav_bad_overwrite` | 400 (or 403 for a `Destination` outside the user's file home): a bad header of COPY, MOVE or LOCK (dav-2) |
| `dav_not_copyable`, `dav_not_movable`, `dav_not_deletable` | 403: a resource with no row, such as a home or the root folder of an entry (dav-2) |
| `dav_name_shown` | 409: a write to a name that the server made for a duplicate (section 13.3, dav-2) |
| `dav_parent_missing` | 409: a missing parent (dav-2) |
| `dav_bad_name` | 400: a name that the files service refuses (dav-2) |
| `dav_exists`, `dav_put_collection`, `dav_put_not_a_file` | 405: a MKCOL on a resource that exists; a PUT on a collection (dav-2) |
| `dav_mkcol_body`, `dav_mkcol_kind`, `dav_mkcol_props` | 415, 403 with `DAV:valid-resourcetype`, 403: an extended MKCOL that dav-2 does not take (dav-2) |
| `dav_xml_invalid`, `dav_xml_too_large`, `dav_xml_too_deep` | 400 (413 for a MKCOL body over `maxXmlBytes`): bad XML, or XML over the limits of section 21 (dav-2) |
| `dav_depth_invalid`, `dav_if_invalid`, `dav_sync_level` | 400: a bad `Depth`, a bad `If` header, a bad `sync-level` (dav-2) |
| `dav_sync_too_large` | 507 with `DAV:number-of-matches-within-limits` (section 17.2, dav-2) |
| `dav_walk_row_failed` | `warn` line: a row below a deleted folder that a rule or a hook refused (section 13.2, dav-2) |
| `dav_list_cut` | `warn` line: a list of rows cut at `maxTreeItems` (dav-2) |
| `unauthorized`, `throttled`, `busy`, `not_implemented` | 401, 429, 503 and 501: the codes of the sign-in refusals and of a method that `dav` does not serve (dav-2) |
| `dav_imip_unavailable` | `info` line (section 18.4) |
| `dav_unsupported_component` | 403 with `supported-calendar-component` |
| `path_claim_refused` | A core `warn` line (section 8.5) |
| `basic_signin` | A core auth event (section 8.1) |
| `app_password_limit` | 409 from the core create route: the user has 50 live app passwords |

## 21. Settings

Each key is `pkg.dav.<key>` (env `FERROBASE_PKG_DAV_<KEY>`).

| Key | Type | Default | Meaning |
|---|---|---|---|
| `realm` | string | `"Ferrobase"` | The realm of the Basic challenge |
| `maxObjectBytes` | int | `10485760` | The most bytes of one calendar object or contact |
| `maxXmlBytes` | int | `1048576` | The most bytes of an XML request body |
| `maxXmlDepth` | int | `64` | The deepest element nesting of an XML request |
| `maxExpandInstances` | int | `1000` | The most recurrence instances that one query or free-busy request expands |
| `maxSeriesInstances` | int | `100000` | The most instances that the index computes for one series with COUNT |
| `maxMultigetHrefs` | int | `1000` | The most hrefs in one multiget |
| `maxAnswerBytes` | int | `67108864` | The most bytes of the answer body of one REPORT (`calendar-query`, `calendar-multiget`, the `sync-collection` of a calendar, the reports of a principal; P6 and ruling T9c-B of plan dav-3) |
| `maxTreeItems` | int | `10000` | The most rows of one list of a folder (PROPFIND `Depth: 1`; a longer list is cut with `dav_list_cut`), of one first sync (section 17.2), and the most folders above a row in a walk up the tree (a MOVE, a LOCK). A DELETE, COPY or MOVE has no size limit (dav-2) |
| `syncRetention` | duration | `"30d"` | How long departures and tombstones of a mapped collection are kept |
| `lockMaxDuration` | duration | `"10m"` | The longest lock timeout |
| `maxLocks` | int | `10000` | The most locks at one time |
| `maxLocksPerUser` | int | `100` | The most locks of one user at one time (dav-2) |

- A WebDAV PUT of a file has no `dav` limit. The limit is `files.maxUploadMb` and the field's `maxBytes` (section 8.3), and the body is streamed.
- The app password limit (50) and the credential cache (10,000 entries, 5 minutes) are core values of 1c's kind, not `dav` settings.

## 22. The example package set

The example app gets three packages, each with `peerVersions: { ferrobase: …, dav: '<the dav crate version range>' }`:

| Package | Collections | Entry |
|---|---|---|
| `calendar` | `calendars` (owner, name, description, color, timezone, sort, deleted_at), `members` (calendar, user, role, color), `events` (calendar, ics, ics_mark, dav_name, ical_uid, kind, title, description, location, start, ends, all_day, timezone, recurrence, recurrence_end, status, due, busy_status, organizer_email, updated, deleted_at) | `dav.calendars` `calendar`, alias `/calendar` |
| `contacts` | `books` (owner, name, description), `members` (book, user, role), `cards` (book, vcf, vcf_mark, dav_name, uid, full_name, given_name, family_name, email, phone, org, title, note, kind, deleted_at) | `dav.addressbooks` `contacts`, alias `/contacts` |
| `drive` | `items` (parent, name, is_folder, file, owner, trashed_at, updated), `shares` (item, user, role) | `dav.files` `drive`, alias `/drive` |

- The files package is `drive`, not `files`: `files` is a reserved package name (packages-4, section 6.1) (ruling 8).
- The rules: the owner reads and writes; a member with role `reader` reads; a member with role `writer` writes objects. So a shared read-only calendar exists in the tests.
- Each package has a seed: two users, a calendar each, one calendar shared read-only, one shared to write, events with a series, an EXDATE, an override, an all-day event and a DST crossing; an address book each with a group; a folder tree with three files.
- Each package has a small web screen that lists its rows, so the manual check (section 23.5) sees the same rows in the web app and in a DAV client.
- The `Registries` types of `dav.*`: the `dav` crate embeds `dav-registries.d.ts`, and `ferrobase types` adds it to each package that names `dav` (this ends `types_rust_peer_later` for registries only).

## 23. Testing

### 23.1 Rules

- Red first: each test fails before its code exists.
- No `sleep`, and no time bound except `HANG_GUARD`. A wait is on an event.
- No random input. Fixtures are files in the crate.
- No fixed port: each test server binds port 0.
- The clock of a test is the core test clock. Expansion tests give the range in the request.

### 23.2 Protocol tests (Rust)

A test server with the example packages and their seed. For each method and each report, tests of:

- ETag, `If-Match`, `If-None-Match: *`, `If-Schedule-Tag-Match`, the `If` header with locks;
- the sync token: an add, a change, a delete, a move between calendars, a rule change that hides a row, a token below the horizon, a token of another database (after a restore);
- recurrence: EXDATE, RECURRENCE-ID overrides (a moved instance, a cancelled instance), a DST crossing (Europe/Berlin and America/New_York), all-day series, a floating time, `expand` and `limit-recurrence-set`, the expansion cap;
- the index mark: a web write of the title, then a GET gives the merged text with the alarms and the attendees kept;
- permissions: a shared read-only calendar (PUT 403, `current-user-privilege-set` read only), another user's calendar (404), another user's path (404), an unreadable object in a multiget (404 in its response);
- limits: each cap of section 21, `Depth: infinity`, a big XML, a deep XML;
- bad input: each precondition of sections 14.4 and 15, a bad XML, a bad token;
- sign-in: no header (401 and the challenge), a wrong password (401), the throttle (429), an app password, the account password of a user with a second factor (401), `requireMfa` (401), a disabled user (401), the cache (one Argon2 check for 8 requests), a revoke that ends the cache at once;
- hooks: a refusal, extra columns, a throw (500, an error id, no row written);
- scheduling: REQUEST to two local users, REPLY that updates the organizer's copy, CANCEL, an outside attendee (5.1), free-busy of a readable and an unreadable calendar;
- the transport rule: Basic over plain HTTP from a non-loopback peer gives 403.

### 23.3 Conformance suites

- **litmus** (WebDAV) runs in CI against a test server, on `/dav/files/<user>/drive/`. Each group passes. In dav-2 the CI job `dav` runs `tools/dav-conformance/litmus.sh`, which fails on a failure or a warning, with one exception: the warning `delete_fragment` of `basic` (owner decision, 2026-12-20). hyper builds the request URI with `http::PathAndQuery::from_shared`, which cuts the request target at `#` before a handler sees it, and RFC 9112 does not allow `#` in a request target. A second warning, or any other warning, fails the job. `tools/dav-conformance/litmus-check.sh` is the check of the litmus output; `tools/dav-conformance/litmus-check-test.sh` tests it on fixtures, in the CI job `dav` before litmus.
- **CalDAVTester** (Apple CalendarServer) runs in CI where practical: the suites for CalDAV reports, recurrence, sync and CardDAV. Its Python runtime is pinned in a CI image. The plan of dav-6 lists the suites that run and the tests that are skipped, with a reason for each. A skip needs the owner's approval.

### 23.4 Recorded client flows

- Recorded request flows of Apple Calendar and Apple Contacts (macOS and iOS), Thunderbird, DAVx5 and Finder: setup, first sync, a create, an edit, a delete, a second sync, a move, an invitation.
- The recordings are made one time against a test server, by hand. Ids, dates, ETags, tokens and credentials are normalized. They are fixtures of the crate.
- A test replays each flow against a fresh test server and compares the status codes and the XML after the same normalization. No real client runs in a test.

### 23.5 The manual check

At the end of dav-6, a person connects each client of section 23.4 to a server with the example app, and does each step of the flows. The result goes into the plan's ledger.

## 24. Plan parts

| Part | Contents | Depends on |
|---|---|---|
| dav-1a | Core auth: app passwords (`_api_tokens` kind, routes, CLI, revoke paths), `Auth::verify_basic`, the credential cache, `PackageContext::auth()` | 4b, 4c (merged) |
| dav-1b | Core data: the act-as-user handle, `system()`, the `can_*` checks, addressing of entry collections (ruling 3), the files-service handle, `PutError::NoSpace`, departures, `_horizons`, retention floors, `watch` | 4b, 4c |
| dav-1c | Core routing and registries: shared paths and `claimed_paths`, `call_registry_of`, the `Registries` types of a Rust package | 4b, 3c-1 |
| dav-2 | The `dav` crate, its decl and feature; vendored `quick-xml`; the litmus spike that decides `dav-server` (first task); sign-in; paths; WebDAV class 1 and 2, locks, dead properties; `dav.files`; `sync-collection` for folders; the `drive` example package | dav-1a, dav-1b, dav-1c |
| dav-3 | CalDAV: vendored `calcard` (and `rrule` or `chrono-tz` when needed); `dav.calendars`; the index and the mark; PUT, GET, MKCALENDAR; `calendar-query` with expansion; multiget; `sync-collection`, ctag; time zones; VTODO; the `calendar` example package | dav-2 |
| dav-4 | CardDAV: `dav.addressbooks`; extended MKCOL; `addressbook-query`; multiget; vCard 3 and 4; the `contacts` example package | dav-3 (shares the object layer and the index mark) |
| dav-5 | Scheduling and free-busy: the inbox and outbox, iTIP, REPLY to the organizer, `delivered`, 5.1 for outside attendees, free-busy | dav-3 |
| dav-6 | Conformance: litmus and CalDAVTester in CI, the recorded client flows and their replay, aliases end to end, the manual check | dav-2 to dav-5 |

- dav-1a, dav-1b and dav-1c can run in parallel. dav-4 and dav-5 can run in parallel after dav-3.
- Each part ships alone and leaves a server that builds and passes its tests.
- litmus runs in CI from dav-2. dav-6 adds the other suites.

## 25. Rulings

Format: `Ruling: <what> — <why> — <cost if wrong>`. **[hard]** marks a ruling that is hard to reverse.

1. Ruling: `dav` has no required setting; it is active when installed — a Rust package is installed only when the app names it, so an install already says "serve DAV"; each setting has a safe default; with no entry nothing is served — an app that names `dav` (or a package that peers it) serves DAV on its HTTP port at once; an operator who does not want that must remove the package or its feature.
2. Ruling: an alias is a shared top-level path: DAV takes a request whose method is not GET or HEAD, or that has Basic credentials; the web shell takes the rest; the claims come from the registry data at each generation (a new core feature) — in Ferrobase `/calendar/` is also the package's client mount (packages-4, section 14.1), and tinycld's aliases lived beside `/a/…` — a client that probes an alias with an anonymous GET gets HTML; a web route at the same path that a browser calls with a DAV method is unreachable.
3. Ruling: a Rust package can address the collections that the entries of its own registries name, owned by the entry's package — a Rust package cannot peer a JS package, and the entry's package consented by naming `dav` as a peer — a boundary of packages-4, section 7.2 widens; a bug in the entry check could let `dav` touch a collection that no entry named.
4. Ruling: a new `PackagePool::call_registry_of` calls the entries of one package — `call_registry` calls each entry, and a write must run only the hook of its entry's package — a small core addition; without it each DAV write would wake each package's hook.
5. Ruling: the core writes `_departures` (collection, scope, id, seq) in the write transaction for each watched scope column, and keeps a horizon for each watched collection **[hard]** — a tombstone has no parent, so a calendar cannot know that an event left it; an exact `sync-collection` needs the old scope; a second writer path (from the change stream) would be async and could lose a change — a new core table on the write path; each write of a watched collection costs one more row when it deletes or moves.
6. Ruling: an index mark (a hash of the index columns at the DAV write) finds a web edit, and a read merges the changed columns into the raw text — the web app writes columns, not text; without a mark the raw text would hide the web edit — the merge can drop a client property that conflicts with the web edit; the object collection needs one more column.
7. Ruling: the object collection has an `href` column with the client's resource name; a web-made row gets `<row id>.ics` — clients choose names that are not the UID, and a later GET must find the same name — one more column; a name change by the web app is not possible.
8. Ruling: the example files package is named `drive` — `files` is reserved (packages-4, section 6.1) — none; tinycld uses `drive` too.
9. Ruling: the Basic verify handle keeps a credential cache for 5 minutes, keyed by an HMAC of name, password and protocol, ended by each `_auth_changes` row — Argon2id on each DAV request would fill the hash queue and give 503 to normal clients — memory for 10,000 entries and one indexed read for each hit; a bug in the end-by-`_auth_changes` check would let an old password work for up to 5 minutes after a change.
10. Ruling: an app password is 20 characters in 5 groups of 4, about 98 bits, stored as an HMAC, found by the user's name **[hard]** — people type it on phones; the user name of Basic gives the rows to compare, so no id part is needed — a user with 50 app passwords costs 50 HMAC compares for each miss of the cache.
11. Ruling: the well-known paths answer 301 to `/dav/` with no credential check — RFC 6764 and tinycld; the principal comes from the next authenticated PROPFIND — a client that wants a redirect straight to its principal makes one more request.
12. Ruling: the path layout of section 10.1, with user ids in paths and another user's id answering 404 **[hard]** — clients store these URLs; ids do not change when a name or an email changes — the URLs are long and do not show the user's name.
13. Ruling: dead properties are stored in `_dav_props`, private to the user who set them, at most 64 for each resource **[hard]** — Apple writes view properties that are not shared data — two users of a shared calendar do not see each other's dead properties.
14. Ruling: a REPLY updates the organizer's row with `system()`, and changes only the replying attendee's PARTSTAT and SCHEDULE-STATUS — the attendee cannot write the organizer's row by the rules, and the owner's general rule permits own access logic — a bug in the check could let one user change another user's event; tests cover each field.
15. Ruling: a query over the expansion cap or a multiget over its cap answers with `DAV:number-of-matches-within-limits` (507 for a query, 403 for a multiget), `no-uid-conflict` is 409, `max-resource-size` is 413, `valid-sync-token` is 403 — the RFCs name these elements; owner decision 8 sets 400 and 415 for bad data only — a client that expects another status for these rare cases shows a generic error.
16. Ruling: a floating time is indexed in the calendar's time zone, else UTC; the raw text stays floating — a time-range query needs an absolute time — a calendar with no zone shows floating events at UTC in queries.
17. Ruling: each entry can name a soft-delete column; a row with it set is missing for DAV, and DELETE sets it — tinycld's contacts and drive use soft delete and a trash — a client cannot see the trash.
18. Ruling: two rows with the same name in one folder show the second as `<stem> (<6 id characters>).<ext>`; a tree operation has at most `maxTreeItems` rows — the web app permits duplicates, WebDAV does not; an unbounded tree in one transaction holds the writer — a renamed view can surprise a user; a large folder cannot be copied in one request.
19. Ruling: an entry that fails its schema check is left out of the generation with an `error` line, and its resources answer 404 — a registry check sees only JSON, not the schema; one bad entry must not stop DAV for the other entries — a typo in an entry shows as 404 in a client until someone reads the log.
20. Ruling: a text built from index columns is deterministic (fixed PRODID, DTSTAMP from the row time, fixed property order) and is not stored at a read — the ETag must be the same at each read; a read must not write — each read of a web-made row builds the text again.
21. Ruling: the sync token is `urn:ferrobase:dav:sync:<database id>:<entry>:<scope>:<seq>` **[hard]** — RFC 6578 needs a URI; the database id makes each token invalid after a restore — clients store it; a change of form invalidates each token one time (a full sync, no data loss).
22. Ruling: `transp` and `organizer` are optional index columns beyond the owner's list — free-busy needs TRANSP, and the web app needs the organizer to show an invitation — two more optional fields in the entry format.
23. Ruling: a free-busy request about a user with no calendar that the asker may read gets an empty VFREEBUSY with status 2.0 — a different answer would say which users exist — the asker cannot tell "free" from "not shared".
24. Ruling: dav-1 is three parts (auth, data, routing) that run in parallel — they touch different crates — none.

## 26. For the owner

Each item is decided as its ruling says. The owner can veto. **[hard]** marks the items that are hard to reverse.

1. **[hard]** The path layout and the sync token form (rulings 12, 21). Recommendation: accept.
2. The alias as a shared path, and the core feature for it (ruling 2). Recommendation: accept. The other choice is aliases under `/dav/` only, which loses the short addresses that the owner asked for.
3. `_departures` in the core write path (ruling 5). Recommendation: accept. It is the one way to make `sync-collection` exact for moves and deletes.
4. The index mark and the merge (ruling 6). Recommendation: accept. Without it, a web edit is invisible to DAV clients while the raw text exists.
5. `dav` active when installed (ruling 1). Recommendation: accept.
6. **[hard]** The app password form (ruling 10). Recommendation: accept.
7. The widening of what a Rust package can address (ruling 3). Recommendation: accept, with the test that an entry cannot name a collection of a package other than its own.

## 27. Open risks

1. **calcard is frozen.** The crate gets no more releases. Ferrobase owns its fixes in `vendor/`. A bug in RRULE expansion or in a VTIMEZONE edge case is ours to fix. `rrule` is the fallback for expansion, and the recurrence tests (section 23.2) are the guard. The plan of dav-3 reads calcard's expansion code and lists the known gaps first.
2. **dav-server fit.** Closed (dav-2). The spike (section 13.1) found that the fit costs more than an own layer, so dav-2 has its own RFC 4918 layer (section 28).
3. **Client quirks.** Apple, Thunderbird and DAVx5 each have habits: Apple's `X-ADDRESSBOOKSERVER-*` groups, PROPPATCH of many view properties, anonymous probes; DAVx5's sync-token edge cases; Finder's lock and `._` files. The recorded flows catch the known ones. A client of a new version can bring a new one. An alias probed with an anonymous GET is one such quirk (ruling 2). A PROPFIND with no `Depth` header is another: RFC 4918 makes it `infinity`, so it gets 403; a client that omits the header for a Depth 0 read fails. The recorded flows show if a supported client does this; if one does, the owner decides an exception.
4. **Tombstone and departure retention.** 30 days of departures for each move and delete of each watched collection can be many rows for an app with heavy edits. A client away more than 30 days does a full sync. The trim runs as for tombstones.
5. **Scheduling without mail.** Until the `mail` package exists, invitations to outside people are not sent. A user can think that they were. The organizer's client shows `5.1`; Apple shows a warning badge, other clients may not.
6. **The index mark merge.** A web edit and a client edit of the same event between two syncs: the client's PUT with `If-Match` fails with 412 (the merged text has a new ETag), and the client takes the server's version. Clients handle 412 in different ways; some ask the user.
7. **Argon2 and many clients.** The credential cache helps one user's parallel requests. Many users who sign in at once (after a restart, the cache is empty) still share the hash queue. App passwords avoid Argon2.
8. **CalDAVTester in CI.** It is old Python with many suites that assume the CalendarServer. "Where practical" can mean a small subset. Section 23.3 makes each skip visible.
9. **Locks lost at a restart.** Finder and other clients can keep a stale lock token. Their next write with the old token in an `If` header gets 412, and the client must lock again. Some clients show an error.

## 28. Crates

| Crate | Version | Part | Note |
|---|---|---|---|
| `calcard` | 0.3.14 | dav-3 | MIT or Apache-2.0. Vendored in `vendor/calcard`; Ferrobase owns fixes |
| `quick-xml` | 0.42.0 | dav-2 | MIT. Vendored in `vendor/quick-xml` (dav-2) |
| `dav-server` | 0.12 | Not used | Apache-2.0. Test (c) of the spike failed (2026-12-19). The evidence is below the table |
| `rrule` | the newest at plan time | dav-3 (fallback only) | MIT or Apache-2.0. Vendored only when used |
| `chrono-tz` | the newest at plan time | dav-3 | MIT or Apache-2.0. IANA zones, when calcard's are not enough |
| `sha2` | 0.11.3 | dav-1, dav-3 | In the workspace |

The spike of `dav-server` (`spike/dav-litmus`):

- (a) litmus 0.13 passes in the five groups with `MemLs` (41 of 41 lock tests). With `FakeLs`, 11 of 39 lock tests fail.
- (b) An 8 MiB PUT streams to `write_bytes` with no full copy. The chunks are up to 504 KiB (the frame size of hyper), not 64 KiB.
- (c) Fails. A PROPFIND of `/cal/x/` can go to code outside `dav-server` by a route before it. But `dav-server` keeps its property writer private (`pub(crate)`, `xmltree`) and takes no live property from the trait. So the two layers would have two property modules. `REPORT sync-collection` answers 501.
- (d) Holds. The user name reaches `metadata`, `open` and each other call.
- The decision: `dav` has its own RFC 4918 layer on `quick-xml`.

No crate with an AGPL, GPL or LGPL licence. A plan that adds a crate checks its licence and its dependencies' licences with `cargo deny` (or the workspace's licence check).

### Crates that change

| Crate | Parts |
|---|---|
| `ferrobase-auth` | dav-1a: app passwords, `verify_basic`, the cache, routes, CLI |
| `ferrobase-data` | dav-1b: departures, `_horizons`, retention floors, `NoSpace`, the user write path for packages, the `can_*` checks |
| `ferrobase-packages` | dav-1a, dav-1b, dav-1c: `PackageContext::auth`, `as_user`, `system`, `files`, `changes`; `PackagePool::call_registry_of`; `RustPackage::claimed_paths` |
| `ferrobase-js` | dav-1c: `call_registry_of` |
| `ferrobase` | dav-1c: shared paths in the top-level dispatch; dav-2: `pkg-dav` in `default` and in `rust_packages.rs` |
| A new crate `ferrobase-pkg-dav` | dav-2 to dav-6 |
| `example` | dav-2 to dav-4: `drive`, `calendar`, `contacts` |

## 29. What is built

This section lists what each part builds. Each part adds a "Built in" line and the decisions that its plan made, as packages-4, section 26 does. Where a decision differs from the text above, this section decides.

- dav-1a: built (plan `docs/plans/2026-12-17-dav-1a.md`). Owner decision of 2026-12-17, which changes section 8.1: app passwords use normal database calls where possible. The metadata of each app password (`user`, `name`, `scopes`, `created`, `last_used`) is a synced core collection `app_passwords`, with read and delete rules for its owner only and no client create or update. A user lists and revokes app passwords through normal sync queries and deletes. A core auth trigger on the delete revokes the secret row. The secret (a keyed hash) stays only in the private table `_api_tokens` and never syncs. One create call (`POST /api/auth/app-passwords`, step-up; an RPC when part 2d exists) makes the text and gives it one time. There is no list route and no revoke route. The R5 field `appPasswords` is dropped. The operator path is the control ops and the CLI `ferrobase auth app-password list|revoke`. Also accepted: a Basic user acts with the rule value `_session.kind == 'server'`. Plan: `docs/plans/2026-12-17-dav-1a.md`. Decisions of the build, where they differ from section 8.1 this section decides:
  - The credential cache does not read `_auth_changes` (a work queue, and a password change writes no row). A hit is valid only after one read of the current state of the credential: the secret row is live, of the same user, with the protocol in its scopes, and the user is not disabled; for the account password, the keyed hash of the stored PHC equals the one of the entry, the user has no confirmed second factor, and `requireMfa` is off. A master key rotation clears the cache.
  - The entry of the account password holds a keyed hash of the PHC text, never the PHC text. The cache key is a MAC with length-prefixed parts: the normal-form name, the password and the protocol.
  - The cache has one flight for each key: a miss marks the key pending, and each other request of that key waits and takes the result. A dropped flight frees its waiters. A miss costs one Argon2 hash, with these exceptions that run no hash: an app password that matches (also when its scope is wrong), and a name or a password that is too long. The hash is against a dummy for an unknown name and for a user that cannot use the account password (a second factor, `requireMfa`, or no password). For any other user it is against the stored PHC text, a disabled user too. So the time of a refusal does not show if the name exists.
  - The text of an app password is 20 characters of `abcdefghjkmnpqrstuvwxyz23456789`, shown in 5 groups of 4 joined by `-`. The input is made normal (lower case, no `-`, no space) before the MAC, and the stored MAC is of the normal form.
  - A reset by R14, an operator password set, a disable, a master key rotation and `secrets.reset` delete the collection rows of the user (a rotation and `secrets.reset`: of each user), so the clients see the deletes. After a rotation each device needs a new app password.
  - A Basic user acts with the session kind `server` (`User::server`); no new rule value was added. `PackageContext::auth()` gives a narrow handle with `verify_basic` only.
  - A Basic success clears the name counter only, not the address counter (departure from 8.1 step 7): one valid account must not reset an address that guesses other names.
  - The `ferrobase-data` guard refuses, outside the auth scope, DDL on `app_passwords` (drop, alter, rename, a new trigger on it, a table or view with its name) and an UPDATE of its `id` or `user`. So a row delete is the only way to remove a row, and it always revokes its secret.
  - A late disable effect deletes each row whose secret is revoked.
  - A live secret whose row is gone is refused.
  - "Must change the password" of 8.1 step 5 has no core state yet, so there is nothing to refuse.
- dav-1b: built (plan `docs/plans/2026-12-17-dav-1b.md`). Accepted by the owner (2026-12-17): `_horizons` has five columns (`collection`, `seq`, `package`, `scope_column`, `retention_ms`), and it also stores the watch set, so that the watches survive a restart. Controller ruling (2026-12-17): the primary key of `_horizons` is (collection, scope_column), with a sixth column `live`, and `_departures` has the column `scope_column`, so that one collection can have departures on several scope columns (mail-2 relies on this). The decisions that differ from the text above or add to it:
  - `PackageData` is the type for `UserData`: `as_user` and `system` give the same API (plan ruling 2).
  - The expected versions are a list beside the ops (`Database::write_checked`), not a field of `Op` (ruling 6). The check runs after the transaction guards and the `not_found` check, so a hidden row is `not_found` with any version.
  - `Hook` has no status: the core gives none for a hook refusal (ruling 7). `dav` maps it to 403.
  - A package addresses a collection through the walk of the entry values of its own data registries: depth 32 or less, and the owner of the collection gave the value and names the package as a peer. The raw SQL handle does not get it (ruling 9).
  - The S3 store gives no `NoSpace` (ruling 13).
  - `_horizons` has six columns with the key (collection, scope_column). `_departures` has the scope column. The watch set is stored (rulings 14, 15).
  - Horizon rules: the first watch starts at the current number, a watch that comes back after it ended starts at the current number, and each removal of a tombstone or a departure and each data step with no capture raises it (ruling 16).
  - F-horizon: `horizon` is `None` for a watch that ended (`live = 0`), as for a pair that no watch named and after an uninstall deleted the rows of the collection. An ended watch writes no departure, so no token is valid for it. The `_horizons` row of an ended watch keeps its number, and the trim still raises it.
  - An insert with an expected version is `invalid_row`. An insert has no row to compare.
  - The address check reads the entry values only when the pool generation changes. A check in a known generation reads no registry. F-key: the cache key is the pool (by identity) and its local generation, because a new pool (an install or an uninstall) counts its generations from 0 again.
  - The trim is static SQL with bound values: a departure and a tombstone of a watched collection keep the longer of the core retention and the retention of the watch (ruling 17).
  - The reads of a scope are `changed`, `departed`, `newest_in_scope`, `horizon`, `newest_seq` and `database_id` (ruling 19).
  - T2-C1: a watch of a (collection, column) that is live for another package is `watch_taken`. A row with `live = 0` can be taken.
  - T3-D1: an uninstall also ends the live watches that the removed package holds on collections of other packages.
  - T3-D2: the departures of an ended column in a collection that has another live watch are trimmed with the core retention.
  - T4-page: a page of `changed` or `departed` never splits one sequence number, so a page can pass `limit` by the rows of one commit.
  - T6-decided: `write_checked` has a `decided` argument, the generation of the code that the caller used. The writer refuses a write of a generation that is no longer live.
  - T7-code: in `serve`, the code source gives the live pool with its generation at each call, so the `decided` check holds. `dev` gives unpinned code.
- dav-1c: built (plan `docs/plans/2026-12-17-dav-1c.md`). Where it differs from the text above, or names what the text did not:
    - Trait methods, not decl fields (plan ruling 4): `RustPackage::claimed_paths(&self, &PackagePool) -> Vec<SharedPath>` and `RustPackage::registry_types(&self) -> Option<&'static str>`, both with a default body. `SharedPath` is a path and a predicate on the method and the headers only (ruling 3).
    - A refused claim (rulings 5, 7): a claim is refused when it is not a top-level path, when `dev` answers it for the native client, or when it overlaps a core prefix, a declared path of any installed Rust package, or an earlier accepted claim. The order of the claims is the order of the installed Rust packages, then the order that the package gives. One `warn` line `path_claim_refused` for each refused claim and each pool generation, with the reason `not_a_path`, `native_path`, `core_path`, `declared_path` or `claimed_path`.
    - No check against the client mounts of JS packages or the routes of the web shell (ruling 6): a shared path is shared with the web shell by design.
    - The claims are cached by pool generation (ruling 8): `TopLevel::with_claims` turns them on, and the cache is a field of `TopLevel`. The key is the pool, its generation and the claimers of the routes. No lock is held while a package computes its claims. A reload that changes the server code gives a new generation, so the claims are computed again. A panic in `claimed_paths` or in a predicate is caught. After a panic in `claimed_paths`, that package claims nothing in that generation. After a panic in a predicate, the request goes to the web shell. Each caught panic writes one `error` line with the event `path_claim_panicked`.
    - The claimers and a package installed live (ruling 9): each installed Rust package of the start, active or inactive, is a claimer. A claim of an inactive package answers 503 `package_inactive`. A package that an operation installs claims no path until the next start. A package that an operation removes loses its claims.
    - The order of the dispatch (ruling 10): declared path, then claim (throttle and transport rule first, then the package), then the web shell. In `dev` the native paths come before the claims. The predicate refuses a request before the throttle, so a request that the web shell serves does not count in the throttle of class R.
    - The form check of the types text (ruling 13): `RustPackages::new` refuses a text that has not the form of a module augmentation of `ferrobase:server` with `interface Registries {`, or a member that is not a registry of the decl (`manifest_registry_types`). After the interface only blank lines, `//` lines and the closing `}` of the module are allowed, and that `}` is required. `ferrobase types` writes the text of each Rust peer at the end of the declaration file of a JS package. `types_rust_peer_later` stays for collections.
    - `call_registry_of` runs the entries of one package only; `PackagePool::of` makes the handle for the binary (ruling 12).
    - Known limits: a dot segment in a request path is not normalized (`/fbalias/../api/x` reaches only the claiming package's fallback). The panic hook of the process still prints a caught panic and sends it to Sentry.
    - Left to `dav` (dav-2, dav-6): an alias as another root of the whole DAV tree, and the hrefs of the root that a client used.
- dav-2: built (plan `docs/plans/2026-12-18-dav-2.md`). The decisions of the plan and of its build, where they differ from the text above or add to it:
  - The spike (section 13.1, plan ruling 2): `dav-server` is not used, because test (c) fails. `dav` has its own RFC 4918 layer on the vendored `quick-xml`. Section 28 has the evidence; `spike/dav-litmus/README.md` has the details.
  - Ruling 3: "vendored" is the model of `vendor/oxc_react_compiler`: the published files, a `VENDORED.md` and a hash test.
  - Ruling 4: the four registries and the full shape check of their values are in dav-2. dav-2 serves `dav.files` only. A `dav.calendars` or `dav.addressbooks` entry passes its check, and its home is empty until dav-3 and dav-4.
  - Ruling 5: one `provide` call gives one entry, an object (sections 9.2 to 9.4).
  - Ruling 6: `dav.hooks` is `Cardinality::One` (one entry for each package), with `max_entries` 64 for the bundle and a limit of 5 s.
  - Ruling 9, changed in the build: the mapping is parsed and checked at the first request of each pool generation. The cache key is the pool identity (`PackagePool::pool_key`, a new core method) and the generation. A newer generation of the same pool wins. The build and its `watch` call run behind one async gate, so the watch set is always the set of the cached mapping.
  - Ruling 10: a new core read `PackageData::collection_def` gives the schema of an addressable collection.
  - Ruling 12: the file home and the root folder of an entry have no `sync-collection` (403 `DAV:supported-report`). Each folder below a root has it.
  - Ruling 13, changed in the build: a DELETE or COPY has no size limit (section 13.2). DAV marks only the folder row in the request, and a durable walk marks the rows below. The `drive` example marks its own web trash with a durable job (`drive-mark`), one page of 100 children for each run, so a web trash of any size succeeds. `dav_tree_too_large` is not a code.
  - Ruling 15: a duplicate name shows as `<stem> (<last 6 id characters>).<ext>` for the second and later rows in id order. A write to a shown name is 409 `dav_name_shown`.
  - Ruling 16: one `Range` gives 206. More than one range, or a range that does not parse, gives 200 with the whole body. A range past the end gives 416.
  - Ruling 18: litmus runs in the CI job `dav` on the release binary, in all five groups. The script fails on a failure and on a warning, except the one warning `basic`/`delete_fragment` (owner decision, 2026-12-20).
  - Ruling 20: the `drive` collections and rules. A share is not inherited below one level, because the rule language has no recursion.
  - Ruling 22: `dav.calendars` and `dav.addressbooks` take an optional `objects.modified` (a date column) for `DTSTAMP` and `REV`.
  - Ruling 23: a collection made at a segment that is not a ULID gets a new ULID. The segment is a private property `{urn:ferrobase:dav}segment` of that user, and the resolver finds the collection by it (dav-3, dav-4).
  - Optional keys where section 9 is silent: `parent.name`, `parent.description`, `parent.color`, `parent.timezone`, `parent.order` and `parent.members` of a calendar or an address book, and `items.members` of a file entry. An entry has at most 4 aliases.
  - The private tables are six (section 6.1). `_dav_walks`, `_dav_walk_folders`, `_dav_copies` and `_dav_sync_names` are new. The JS job runner fails a job of a Rust package (`job_unknown`), so `dav` keeps its durable work in its own tables, and `start` resumes it.
  - The `drive` package has no `ferrobase.packages` line in `example/package.json`: that key is for Rust and npm packages. A JS package in `example/packages` is found by its directory.
  - A claim is made for the aliases of each value that passes the shape check. The alias of an entry that the schema check leaves out answers 404 after sign-in. A browser `GET` with no `Authorization` still gets the web shell.
  - `dav_mapping_invalid` is one line for each left-out entry in a generation (two lines for two entries of one name). `members.user` must be the first field of an index.
  - A `set` key of a hook must be a column of the object collection that the entry does not map, read from `collection_def`. Else the call is `dav_hook_failed`. A hook refusal with a status other than 403, 409 or 507 is a 500 that keeps the code `dav_hook_refused` and the reason.
  - A dead property value keeps the attributes of its child elements and `xml:lang` (section 13.5). A stored name has at most 1 KiB.
  - A row write and its `_dav_props` change go in one transaction: a new core method `PackageData::batch_also` runs the user write and static statements on the package's own private tables only. PROPPATCH, MKCOL, DELETE, COPY, MOVE and the walks use it.
  - A stale row at a PROPPATCH, PUT, DELETE, COPY or MOVE is read and checked again one time, then 409. At a PROPPATCH the hook and the check of the sibling names run again.
  - Privileges: the `unbind` of a folder is `can_delete` of the folder row. Dead properties need only `read` (`write-properties` is false for a reader). `allprop` gives `current-user-principal`. `read-current-user-privilege-set` is given when `read` holds.
  - A PUT with no `Content-Type` stores the type that the files service sniffs, else `application/octet-stream`. Two PUT or MKCOL requests for one new name at the same time can make two rows; they show apart (ruling 15).
  - COPY uses a new core method `PackageFiles::duplicate_for(record, owner)`: the copier owns the new file row, and the blob is shared. The caller reads the source as the user first.
  - The staging mark of a COPY is a public value (section 9.4). A COPY whose entry is gone at the next start leaves its staged rows hidden.
  - A MOVE checks the folders above its target under a gate of the instance. A web MOVE can still make a loop with a DAV MOVE at the same time (section 13.2). The check of a loop runs after an inline overwrite walk of an entry with no cascade.
  - The ETag of a file is the first 32 hex characters of its SHA-256 (section 16.4).
  - Locks bind rows by ancestry, with chains stored at LOCK time; a MOVE drops the locks in the moved tree; a new setting `maxLocksPerUser` (section 13.4). A LOCK that races with a lock of another client can leave an empty lock-null row. A root lock of a user does not bind the share roots that his root lists. A COPY of another user's root row makes rows of the copier.
  - Sync: a token below the horizon is refused, a token at the horizon is valid; a first sync past `maxTreeItems` is 507; `_dav_sync_names` gives the hrefs of departures; the ctag reads have full authority (section 17).
  - The daily trim of `_dav_props` and `_dav_sync_names` (section 13.5).
  - New codes and refusals: section 20.3. The codes `unauthorized`, `throttled`, `busy` and `not_implemented` are the body codes of 401, 429, 503 and 501.
  - The core changes of dav-2: a panicking predicate of a claim logs one `path_claim_panicked` line, and that claim then refuses each later request of the generation with no run of the predicate. The core removes dot segments (also `%2e`) from a request path before the match of a declared path, a claim or a route of `/api/<package>/`. A path that climbs above the root, or above the package root, is not given to the package. An encoded `/` (`%2f`) stays encoded. This ends the known limit of dav-1c.
  - A DAV soft delete (a DELETE of an entry with `deletedAt`) removes the dead properties of each user of the row, and the walk removes those of the rows below it. A web restore then brings the rows back with no dead properties.
  - The fixes of the final review: a PROPPATCH of `displayname` also checks the locks of the folder (a rename is an unbind and a bind, RFC 4918 section 7.4). A tree COPY does not copy or read a folder that it made, because a MOVE at the same time can put the target below the source. The roll back of a COPY clears the staging mark of each folder that it keeps (a folder that holds a row of the user): the folder takes the trash mark of its parent, else no mark. The hook `kind` is required, and its values are `calendars`, `addressbooks` and `files` (section 9.5). A `start` with another context than `router` writes an `error` line `dav_state_mismatch`.
  - The `drive` example: a user cannot set the staging mark (`dav_staging_mark`), and a row that a user puts into a staged folder gets no mark. So the roll back of a COPY keeps the row and its folder.
  - litmus `basic` gives one warning, `delete_fragment`. hyper builds the request URI with `http::PathAndQuery::from_shared`, which cuts the request target at `#`, so no handler sees the fragment. RFC 9112 does not allow `#` in a request target. Owner decision (2026-12-20): `litmus.sh` permits this one warning and no other. A second warning, any other warning, or a failure fails the CI job `dav`.
- dav-3: built (plan `docs/plans/2026-12-18-dav-3.md`). The decisions of the plan and of its build, where they differ from the text above or add to it. "Ruling N" and "PN" are rulings of the plan; "T…" and "controller" are rulings of the build (the ledger of the plan):
  - **The core read `find_within`** (Task 0, owner answer 3 of 2026-12-21, P7, P15). `PackageData::find_within(collection, filter, order, limit, max_bytes)` (over `Database::find_records_within`) gives `RowsWithin { rows, stop }`: the rows in order while the sum of their stored bytes is at most `max_bytes`, and at most `limit` rows. The stored bytes of a row are the byte length of each TEXT or BLOB column, 8 for an INTEGER or a REAL, 0 for NULL, measured before the copy, also for a column that a field read rule hides. `stop: ByteStop { next, next_bytes }` names the first row that did not fit. A hidden row is never read, counted or named. `find` keeps its behaviour. `dav` reads each page of object rows with 50 rows and 64 MiB (`PAGE_BYTES`); after a stop it goes on at `id >= next`. A row whose stored bytes alone are above 64 MiB is left out of each list with one `warn` line `dav_row_too_large` (the entry and the row id), and a GET of its path is 507 `dav_row_too_large`.
  - **`calcard`** 0.3.14 is vendored in `vendor/calcard` under its MIT option, without `resources/` (owner answer 1), with no local change (owner answer 2; ruling 4: a hash test, no patch file). The feature `jmap` is on: with it off, the crate gives two `dead_code` warnings, and CI denies warnings (controller ruling of Task 1). `jmap` adds `jmap-tools` 0.1.8 (Apache-2.0 OR MIT), `uuid`, `serde_json` and, through `uuid`, `sha1_smol` 1.0.1 (BSD-3-Clause, with `unsafe`; accepted as a dependency, controller ruling of Task 1). `rrule` is not vendored: no gap needs it. `chrono-tz` comes from the dependencies of `calcard` (P11).
  - **The gaps of `calcard`** (ruling 3, section 27 risk 1), each pinned by a test on the unchanged copy (`crates/ferrobase-pkg-dav/tests/calcard_gaps.rs`). `dav` uses `calcard` only to parse, to write and to list the local dates of one RRULE (P1), and does the correct work in its own code:
    - G1: `expand_dates` has no time window, and each walked instance counts toward `limit`. `caldav/series.rs` cuts UNTIL to the window end.
    - G2: a VTIMEZONE resolves only by its TZID, `X-LIC-LOCATION` or a Microsoft id; its rules are not read. `dav` matches a custom zone by fingerprint (ruling 5).
    - G3: an RRULE that does not parse is text (one instance, no error); one that does not validate gives an error and no instance. `dav` refuses both at PUT.
    - G4: an override that matches no instance is appended. `dav` keeps an override only when it overlaps the window.
    - G5: the ranges of BYSETPOS and of the BYDAY number for DAILY and YEARLY are `TODO`s of the crate. Pinned: `BYSETPOS=366` and `BYDAY=53MO` (YEARLY) validate; `BYSETPOS=367`, `BYDAY=54MO` and `FREQ=DAILY;BYYEARDAY=366` do not.
    - G6: VJOURNAL parses. `dav` refuses it at PUT.
    - G7: UNTIL in UTC is compared with the local time of DTSTART as if it were UTC. `caldav/series.rs` puts UNTIL in the zone of DTSTART first.
    - G8: an override is matched by (SEQUENCE, RECURRENCE-ID). `caldav/series.rs` matches by RECURRENCE-ID only.
    - G9: a local DTSTART in a DST gap or overlap is an error (`dst_overlap_and_gap`). `caldav/series.rs` applies P5.
    - G10: a DATE-TIME event with no DTEND and no DURATION ends at 23:59:59. `dav` uses `end = start`.
    - G11: EXDATE does not apply to an RDATE; RDATEs do not count toward `limit`. Done in `caldav/series.rs`.
    - G12: after a THISANDFUTURE override, a later EXDATE does not match. Done in `caldav/series.rs`.
    - G13: a VTODO with DUE only ends at 23:59:59 of the DUE day (`vtodo_due_only_ends_at_235959`). `caldav/expand.rs` uses the VTODO table of RFC 4791 9.9.
  - **The example column `ends`.** The schema refuses a column named `end` (an SQL keyword), so `calendar/events` has `ends` and the entry maps `index.end` to it (controller ruling of Task 2; sections 9.2, 22). `events` also has `updated` (set by a `before` hook, named by `objects.modified`) and `deleted_at`; `calendars` has `deleted_at` (ruling 16).
  - **Time zones** (ruling 5, changed by the controller in Task 4). A TZID resolves to an IANA zone of the same name, then to the zone that `X-LIC-LOCATION` names, then by fingerprint: the UTC offset of the VTIMEZONE at 00:00 UTC of the 1st and the 15th of each month of the year of DTSTART and of the next year (48 samples), from its observances (DTSTART, RRULE, RDATE, TZOFFSETTO; FREQ=YEARLY rules only). Of the zones of `chrono_tz::TZ_VARIANTS` with the same offsets, the tie order is: a zone whose name (or its last part after `/`) the TZID or `X-LIC-LOCATION` holds, then a canonical zone (not a link), then the first. The cost of one text is bounded (controller ruling): at most 32 VTIMEZONEs get a fingerprint, at most 200 observances each, at most 100,000 onsets in all. With no match, with another rule, or past a bound, the zone is the fixed offset of the first STANDARD observance, and the PUT writes one `warn` line `dav_tz_unmatched` (each TZID at most 64 characters, control characters removed). The zones are computed for each text; there is no cache (S25).
  - **The index** (sections 14.5, 14.6, 16.5). The index mark is the first 32 hex characters of the SHA-256 of the canonical JSON of the mapped index values, keyed by the spec's keys (ruling 6). An empty mark goes to the merge (P3). `rrule` is compared by its parsed form in the mark and in the merge (`normalize_rrule`), so a web text in another order does not change the mark (controller ruling of Task 4). When the walk of a series with COUNT stops at `maxSeriesInstances`, `recurrenceEnd` is null, and the `warn` line `dav_series_walk_cut` names the entry and the row id (controller ruling of Task 4; ruling 13). A VTODO with none of DTSTART, DUE and CREATED has `start` = `end` = 0 (section 14.6).
  - **The merge** (ruling 7): only the properties of the master whose mapped value differs are set; a changed `start` or `end` moves DTSTART and DTEND of the master and the overrides keep their times; `rrule` set to empty removes RRULE, RDATE, EXDATE and each override; a changed `rrule` keeps EXDATE and each override that is still an instance. No value that differs: the raw bytes. A web edit that does not merge gives the raw bytes with an ETag that is not the raw ETag (`dav_merge_failed`), so an old `If-Match` cannot write over the web edit.
  - **A built text** (ruling 8, section 16.2): `PRODID:-//Ferrobase//DAV 1//EN`, a fixed order of properties, `DTSTAMP` from `objects.modified` (else `start`), a VTIMEZONE from `chrono-tz` with fixed bounds (never `add_missing_timezones`, which reads the clock), lines folded at 75 octets. Each web value is escaped; an `rrule`, `tz`, `status`, `transp` or `organizer` that does not parse is left out (S11).
  - **The UID check** (ruling 9) reads through `as_user`: a row with the same UID that the user cannot read does not conflict. The entry check asks an index on (parent, uid), not a unique one. The check runs again in the write under the gate `objects` of the instance (controller ruling of Task 5, S22): the also step of a batch cannot read a collection, so the gate holds each other DAV write of an object from the check to the commit. The gate binds DAV writes of one process only.
  - **The privilege probe** (ruling 10): a calendar is read-only when `can_create` refuses a row with the mapped required columns only.
  - **MKCALENDAR** (ruling 11, P12): the entry is the first `dav.calendars` entry whose parent collection the user may create in; the path segment `<entry>` must name it, else 403 `dav_mkcalendar_entry`. The insert, the segment check and the segment (`DeadProps::set_segment_in`) are one `batch_also`. A MKCALENDAR is refused when the user owns 1000 live calendars or more, also calendars that the web app made: the count runs again under the gate `new_calendars` of the instance up to the commit (controller ruling of Task 3, S20), and above it MKCALENDAR is 403 `dav_calendar_limit`. The limit and the gate bind DAV MKCALENDAR in one process only; a web insert follows the rules of the app.
  - **Hooks on a parent write** (`HookTarget::Parent`, controller ruling of Task 3): MKCALENDAR and the PROPPATCH of a mapped calendar property call `beforeWrite` with `index: {}` and the parent columns in `set`; a `set` key must be an unmapped column of the parent collection (section 9.5). A PROPPATCH of `calendar-color` by a member who is not the owner writes the member row (S10).
  - **The candidate read** of `calendar-query` (ruling 12) is `find_within` through `as_user` with `parent = P and component = C and deletedAt is null and start < E and (recurrenceEnd is null or recurrenceEnd >= S or end >= S or rrule is not null)`. A VTODO query, and a query with no `time-range` on the component, read each live row of the calendar (P10). The end rule of RFC 4791 9.9 is applied in the exact test.
  - **The caps** (ruling 13, P6): `maxExpandInstances` bounds the instances that one REPORT keeps; all walks of one REPORT are at most 10 x `maxSeriesInstances` steps; the answer body is at most `maxAnswerBytes`. Above one of them: 507 `number-of-matches-within-limits`. `maxAnswerBytes` is a setting (default 64 MiB; controller ruling T9c-B), not a constant as P6 said.
  - **Overlap rules** (Task 7, controller rulings): a VEVENT of zero length (no DTEND and no DURATION, `DURATION:PT0S`, or DTEND equal to DTSTART) matches a window when `window start <= DTSTART < window end` (the point rule, plan ruling 19). A VTODO follows the VTODO table of RFC 4791 9.9, also its COMPLETED and CREATED rows (section 14.6).
  - **The filter** (Task 8): a filter with more than 100 elements, or a `text-match` above 1 KiB, is 403 `supported-filter` (`dav_filter_too_large`). In `calendar-data`, a `comp` with no `prop` keeps each property, and with no inner `comp` keeps each component. `Depth: 0` (or no `Depth`) on a `calendar-query` queries the calendar itself: an empty 207. A text whose expansion gives 400 is left out with the `warn` line `dav_text_unexpandable` (S32). A VALARM time range reaches at most 366 days from its instance (`MAX_ALARM_REACH_MS`, controller ruling T8-A): a farther alarm does not match, the row stays a candidate, and the query writes the `warn` line `dav_alarm_reach_capped`.
  - **`calendar-data`** (ruling 15): a `comp`/`prop` selection, `expand` or `limit-recurrence-set` gives a text that is not the stored bytes, with the ETag of the GET text. In XML, CR is written as `&#13;` (S12).
  - **`calendar-multiget`** (controller ruling T9-A): a readable row is never 404. With no `expand` and no `limit-recurrence-set`, a text that does not parse has its GET bytes and the GET ETag as `calendar-data`; with one of them, `calendar-data` is in a separate propstat with 500 and the other properties are 200. An href of another calendar than the request is 404, also when the user can read it (S6).
  - **Principal reports** (P2, P14, controller rulings T9b-A and T9b-B): a principal collection `/dav/principals/` (`Depth: 1` gives the asker's principal only), with `principal-collection-set` on each principal; the reports run there and on the asker's principal. `expand-property`: at most 2 levels and 100 hrefs. `principal-property-search`: the searchable properties are `displayname`, `CS:first-name`, `CS:last-name` (`users.name`; first and last name match each word), `C:calendar-user-address-set` and `CS:email-address-set` (`users.email`); the match types are `contains`, `equals`, `starts-with` and `ends-with` with `i;unicode-casemap`. Under `anyof` an unknown or hidden clause matches no row; under `allof` an unknown clause gives no result and a hidden one is 403 `dav_search_not_supported`. A `match` above 1 KiB is 403 `dav_search_too_large`. At most 100 results and `maxTreeItems` rows read.
  - **Sync of a calendar** (ruling 14, section 17; item A in the core): the scope is (`objects.collection`, `objects.parent`, calendar id). The rows of a page are read with `find_within`, as the user. One answer has at most 1000 changes, cut on the end of a commit. A sync never cuts the last commit and never gives 507 to a first sync for its size (controller ruling T9c-A): past `maxAnswerBytes` the answer goes back to the end of the last whole commit, with the 507 of RFC 6578 3.6 and that commit's token; with no such commit, the commit is answered whole, and each member past the bound has its short form (href, `getetag` 200 and a 404 `calendar-data`, no other property), with the token of the whole commit. The token form does not change. A first sync of more than `maxTreeItems` members is still 507 with no token. The ctag is the largest of the newest `_seq` of the scope, the newest departure of the scope, the `_seq` of the calendar row and the horizon. `trim_sync_names` reads the scopes of each registry.
  - **Locks on calendars** (controller rulings of Task 5): LOCK and UNLOCK work on calendars and calendar objects (section 5, decision 3). A LOCK of a missing object is 409 `dav_lock_no_object` and makes no row. A PUT that replaces the same row keeps its lock; a replaced other row loses its locks. Another user's lock shows in `lockdiscovery` with no token and no owner.
  - **Soft delete** (P4): a DAV DELETE with `deletedAt` also sets `href` to null. A PUT, COPY or MOVE to the href of a soft-deleted row sets that row's `href` to null in the same batch.
  - **A MOVE** computes the index again in the zone of the target calendar. A stored text that gives no index keeps its columns, with the `warn` line `dav_move_index_kept`.
  - **The `read` hook** (ruling 17) runs only for a text built from the index. Its input has `resource`, `row` and `index`; each `index` key of its result is checked by type (section 9.5, S8). A failed `read` hook gives no text: 500 with an error id (S33).
  - The other rulings of the plan stand as written: 7 (the merge), 8 (the built text), 15, 16, P1-P15 (P7 as changed by owner answer 3).
  - New codes: 403 `dav_calendar_limit`, `dav_mkcalendar_entry`, `dav_mkcalendar_path`, `dav_search_not_supported`, `dav_search_too_large`, `dav_filter_unsupported`, `dav_filter_too_large`; 409 `dav_lock_no_object`; 507 `dav_row_too_large`, `dav_query_too_large`; `warn` lines `dav_tz_unmatched`, `dav_series_walk_cut`, `dav_text_unreadable`, `dav_text_unexpandable`, `dav_merge_failed`, `dav_alarm_reach_capped`, `dav_move_index_kept`, `dav_row_too_large`.
- dav-4: built (plan `docs/plans/2026-12-18-dav-4.md`). The decisions of the plan and of its build, where they differ from the text above or add to it. "Ruling N" is a ruling of the plan:
  - **The index** (ruling 3; differs from 9.3): `email` and `phone` are the EMAIL and the TEL with `PREF=1` or `TYPE=pref`, else the first. `email` is in lower case. `org` is the first part of ORG. An absent or empty value is null. A card with no UID, and a 3.0 card with no FN, is 400 `valid-address-data` (ruling 4).
  - **Versions** (rulings 5 and 17): `calcard` converts no property name, so `dav` maps `KIND`, `MEMBER` and the preference mark between 3.0 and 4.0.
  - **The ETag of a converted answer** (owner decision O1, 2026-12-23): a GET or an `address-data` answer that converts the version has the ETag of the GET text of the stored version. Two byte forms share one ETag, which departs from the strong validator of RFC 9110 8.8.1, so that `If-Match` of a client matches with each version.
  - **Merge and built card** (rulings 6 and 7): as the plan says.
  - **MKCOL** (rulings 8, 14 and 15): the extended MKCOL of RFC 5689 makes a book, as MKCALENDAR does; a plain MKCOL is 403 `dav_mkcol_needs_addressbook`; at most 1,000 books for each user (403 `dav_book_limit`), under the gate of new calendars.
  - **`addressbook-query`** (ruling 12, then a coordinator rule that a query never misses a card; differs from 15): no index column narrows the read. Each query reads the live cards of the book in pages of 50 rows and 64 MiB (P7, not 500 rows) and tests the GET text. `email` and `fullName` hold one value of a card only, and the data core has no text operator. The `limit` element gives 507 past `nresults` (ruling 10).
  - **Groups** (rulings 11 and 16): each member of a group card names a live card of the same book that the writer can read, at most 1,000 members (403 `need-privileges`, `dav_group_member_invalid`). The check runs on each write path, not only at PUT: DAV PUT, COPY and MOVE, and each other write through the write guard of `dav` on the card collection. It runs outside the gate of the object write, so a delete of a member at the same time can leave a member that names no card, as a later delete can.
  - **Core features of this part** (Tasks 3c to 3e): write guards of Rust packages; a guarded row is checked by its version in the writer, with at most 3 attempts and then `write_conflict` (503 with `Retry-After` in DAV), which the client treats as temporary. README, "Rust packages", has the rules.
  - **The ctag and the sync-token** (Task 4b; folders and calendars too): computed as the user (sections 17.2 and 17.3, changed by this part).
  - **The example** (rulings 18 to 20; differs from 22): `books` also has `deleted_at`, and `cards` also has `updated`. `contacts` has no audit and no offboard entry.
  - **Locks** (ruling 21): LOCK and UNLOCK work on books and cards, as for calendars.
- dav-5: not built.
- dav-6: not built. The list of CalDAVTester suites that run and that are skipped goes here.
