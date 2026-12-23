# Remote command line for users and agents: design

Date: 2026-12-21
Status: Research brief (base 9d72e487) with the owner answers of 2026-12-21. Section 0 is binding and wins over the text below it.

## 0. Owner decisions (2026-12-21)

1. **One request/answer API.** The versioned HTTP API below `/api/ferrobase/v1/` is the one request/answer API: records, RPC calls over HTTP, package commands, files and `describe`. It is the HTTP API of 2b:47. The sync websocket stays only for live push and keeps its present calls for the app client. The control socket stays local until the admin API of sub-project 7.
2. **Commands are declared in server code** (`commands.define`), not in the manifest.
3. **`read` is enforced by the server for commands** (section 2d, the enforced form). Functions and `GET` routes keep their present behavior; a change for them is a separate decision.
4. Device grant (RFC 8628) is step 4, in the RFC 8628 wire format.
5. Exit codes: the table of section 2c (3 keeps "needs a decision"; 4-9 as listed).
6. A token may describe and revoke itself: `GET` and `DELETE /api/auth/tokens/current`.
7. Sign-in default scopes `read` + `write`, life 90 days; `admin` only by an explicit flag.
8. A small second program with a brand file (step 5). Windows only when an app needs it.
9. Operator commands (`remote admin`, step 6) wait for the admin API of sub-project 7.
10. A keychain crate is accepted, in the client crate `ferrobase-remote` only.
11. The server keeps a record of each data-changing command for 7 days (safe repeats).
12. Each signed-in user can read names, fields and commands in `describe`; not rules, settings or registries.

Controller rulings (2026-12-21): files are part of the v1 API: the routes below `/api/ferrobase/v1/files/` call the same handlers as the present `/api/files` routes, which stay for the app client. The remote client uses only v1 paths.

Base: origin/main 9d72e487. Method: reading only. No test, build or reproduction was run. "Not verified" marks each open point.
Line numbers are of 9d72e487. "~" marks an approximate line. "Design" is docs/specs/2026-11-30-ferrobase-design.md. "1c" is docs/specs/2026-12-10-auth-1c-design.md. "3c" is docs/specs/2026-12-14-js-3c-registries-listeners-design.md. "2b" is docs/specs/2026-12-04-sync-2b-keys-and-filter-spelling-design.md. "Packages-4" is docs/specs/2026-12-14-packages-4-design.md.

Owner decision (2026-12-21): the generic half of the command line of an app moves into Ferrobase, in a form that agents can call. The half that knows the features of the app stays in the app, as TypeScript.

| Item | Verdict | Size |
|---|---|---|
| Remote sign-in with an API token, contexts | Possible today; the commands do not exist | Small to medium |
| Remote sign-in with a browser (device grant) | Not present. It is a part of gap G7 | Medium |
| Files over HTTP | Present; the command line only calls it | Small |
| Read and write of records over HTTP | Not present as a generic API; planned as its own sub-project (2b:47) | Medium |
| Call of a package route | Present | Small |
| Call of an RPC function over HTTP | Not present: only over the sync socket | Small |
| Package commands | Not present | Medium |
| Machine-readable description | Designed for sub-project 7, not built | Medium |
| Own command name for an app | Not present | Small |
| Operator commands over the network | Designed for sub-project 7, not built | Large; not a part of steps 1 to 4 |

**Recommendation:** a command group `ferrobase remote` in its own library crate. It uses a small versioned HTTP API over the present data functions. Packages define their commands in server code.

**Two choices decide most of the work, and the two are close:** the transport for data (question 1) and the place where a package declares a command (question 2). The recommendation of question 2 differs from the first idea of the task, a declaration in the manifest.

In this brief, "the client" is the command-line program and "the server" is a running Ferrobase. "A context" is one named pair of a server URL and a credential.

**The test case** is an app with its own command line (about 11,400 lines with tests) and eight feature packages that add commands (about 19,400 lines without tests). It gives evidence only. No part of the design depends on it.

## 1. Present state

**The command line works on the local machine only**
- The commands are in `enum Command` (crates/ferrobase/src/main.rs:25-541). They take `--data <dir>`, `--app <dir>` or both. No command takes the URL of a server.
- With a running server, a command uses the control socket `<data>/control.sock`. Only the same uid or root can use it (`peer_allowed`, crates/ferrobase-auth/src/control.rs:405). It has a request version, a closed list of ops (`OPS`, control.rs:316) and extra ops of the server, such as `package.ops` (crates/ferrobase/src/operation/live.rs:542) and `backup.now` (crates/ferrobase/src/backup_service.rs:520).
- Exit codes are 0 success, 1 failure, 2 usage, 3 "the change needs a decision" (main.rs:7-8, README.md:1058-1063).
- The JSON of an error has three forms. `package` and `migrate` give `{"status":"error",…}` (README.md:1065). The control socket gives `{"ok":false,"error":{code,message}}`. `build` and `ota` give `{"error":{…}}`.

**Sign-in and credentials**
- A personal API token has the form `<prefix>_<id>_<secret>` (1c:809). The server stores a SHA-256 (1c:811). The scopes are `read`, `write` and `admin`, and they only take rights away (1c:813-820). A revoke has effect at the next use (1c:823).
- The table `_api_tokens` has a column `kind` (crates/ferrobase-auth/src/schema.rs:95-96). App passwords already use a second kind. So a new kind needs no new table, but it needs code (see below).
- **A token cannot revoke itself.** Sign-out (R4), the list (R29) and the two revokes (R31, R32) all refuse an API token (http/mod.rs:161-168, 538-575; 1c:824). `ApiTokenUse` has only `No`, `Read` and `Admin` (http/mod.rs:50-57).
- The code reads `kind = 'personal'` in ten places: the check of a token, the limit of 50, the list, the revokes and the work after a disable of a user (for example api_tokens.rs:255, 328, 448, 478 and user_changes.rs:206). A new kind must be added to each of them.
- R30 `POST /api/auth/tokens` makes a token. It needs a session with step-up, and a token cannot make a token (crates/ferrobase-auth/src/http/mod.rs:547-556).
- No command and no control op makes an API token. `ferrobase auth token` makes a session and prints its access token (crates/ferrobase/src/auth_command.rs:~185).
- R2 `POST /api/auth/sign-in` gives the refresh token in the body to a client that is not a browser (crates/ferrobase-auth/src/http/session_routes.rs:256-268). So a command line can sign in with a password today. A user who has only an external provider cannot.
- **No device grant exists.** 1c:28: "The OAuth-provider role (device grant, code grant for integrations) | Later. Until then a CLI uses an API token". The `/oauth/*` routes of today are the other side: Ferrobase as a client of an external provider.
- A token over plain HTTP from an address that is not local gets `403 insecure_transport` (README.md:104, 1874).

**Network API for data**
- Records go only over the sync socket `/ws`. No generic HTTP route reads or writes them. Some special routes do: package routes, DAV, and the admin routes for users.
- The server accepts one protocol version: `PROTOCOL_VERSION` and `MIN_PROTOCOL_VERSION` are both 8 (crates/ferrobase-sync/src/protocol.rs:28, 37).
- A list on the socket is `hello`, `sub`, `snapshot`, `unsub`. An order has at most 3 terms and a limit of at most 1,000 (crates/ferrobase-data/src/order.rs:23, 26). A result with no limit stops at 10,000 rows with `too_many_rows` (README.md:2281).
- The protocol changed often: from version 2 on 2026-12-02 to version 8 on 2026-12-18 (git log of protocol.rs). The lowest version is a decision, not a technical limit. The comment at protocol.rs:30-36 gives the reason for each step.
- **No Rust client exists.** The protocol types go one way: `ClientMessage` can only be read and `ServerMessage` can only be written (protocol.rs:53, 683). The TypeScript client needs a JS runtime.
- The socket has no page cursor. A window grows from the start of the order (`query_ordered`, crates/ferrobase-data/src/database.rs:7215).
- A `write` has an idempotency key of 16 to 64 characters, which the server keeps for 7 days (README.md:4079).
- The functions below the socket do not depend on it: `query`, `query_ordered`, `query_aggregate`, `write_keyed` (database.rs:7140, 7215, 7315, 8222) and `get_for_user` (crates/ferrobase-data/src/package_scope.rs:262).
- Files have HTTP routes for upload, download and signed URLs (crates/ferrobase/src/files_http.rs:231-234, README.md:3080-3112). An upload needs no multipart body. A file that is not attached is readable by its owner only (README.md:3112).

**Server code of a package**
- A route answers below `/api/<package>/` (README.md:4142). A token needs `read` for a method that reads and `write` for each other method (crates/ferrobase/src/routes_http.rs:498-499). A body is at most 1 MiB, or 1 GiB for a `stream` route, and a call runs 10 s, or 10 min for a `stream` route (README.md:4327-4329).
- `rpc.define` makes a function `<package>.<name>`. Its arguments are JSON, and no declaration of their form exists. Only the socket can call it (README.md:4083, client/src/server.d.ts:395). The caller is `ctx.user`, and `ctx.db` acts with the rules of the caller (README.md:4246).
- A call runs at most one time. A lost connection gives `unknown_outcome` (README.md:4096).
- All registrations of server code are in one table (`RegistrationKind`, crates/ferrobase-js/src/table.rs:45-81). It has a kind for routes, functions, jobs, registries, channels and listeners. It has none for commands.
- The names of registries come from the server, in Rust, never from the app (README.md:4380).

**Rights of server code**
- `ctx.db` obeys the scopes of the token. `ctx.admin.db` has full authority, also for a caller with a `read` token (README.md:4246). `kv`, `jobs`, `files`, `mail` and `push` do not look at the scopes. So `scope: 'read'` of a function says who can call it, not what it does.
- The grants `fetch` and `sql` bind a package, not a caller. `fetch` is checked for the package of the call, and `sql` for the package of the request (README.md:1311).
- "A grant is consent, not a sandbox" (README.md:1313).

**The manifest**
- `ManifestDefinition` (client/src/manifest.ts:14-39) has no key for commands. The reader refuses each unknown key (crates/ferrobase-packages/src/manifest.rs:269). It does declare other contributions of a package: `config`, `client.nav` and `client.settings`.
- Packages-4:132 is a decision: "The manifest has no list of hooks, routes, jobs, registries or listeners. Server code registers them at load […]. The introspection of sub-project 7 reads the registration table, not the manifest."

**What sub-project 7 plans**
- An admin REST API with an OpenAPI document, stable error codes, a fix hint, `dryRun`, and operation ids with status and log endpoints (Design:484-491).
- An introspection endpoint with the live schema, rules, packages, registries and routes (Design:493; 3c:27).
- A command line that "wraps the same API", is never interactive and has `--json` (Design:497), and an MCP endpoint from the same definitions (Design:504).
- Each control-socket op becomes a route (Packages-4:648).
- Sub-project 7 describes mainly the operator half of this brief.

**A second plan: the HTTP API**
- 2b:47 says: "The HTTP API and the Rust client | Their own sub-project; they use the format of Part A". 2b:12 names the filter format as the format of "the later HTTP API". 2b:72 leaves ids that the server makes to that API.
- No design of that sub-project was found.
- **The server half of step 1 is that HTTP API.** The owner can treat step 1 as this sub-project, or let this sub-project replace the server half of step 1. There must be only one. The "Rust client" of 2b:47 is not a part of this brief: the program here is a client of the HTTP API and has no live data.

**Evidence from the test case**
- Its command line has contexts, device sign-in, a revoke at sign-out and `--output table|json|csv`. It keeps tokens in the keychain of the system, or in a file. It has a public table of exit codes from 0 to 7.
- Its feature commands need files as input (also many files), files as output, and a text body from a file or stdin. They also need long exports. One operation continues while the server restarts, and the client polls it.
- It also runs on Windows. Ferrobase has no Windows target: README.md:15 names macOS, Linux x64 and Linux arm64, and the auth crate refuses to compile off Unix (crates/ferrobase-auth/src/lib.rs:5-6).

## 2. Wanted behavior and design

### a. Command shape

```
ferrobase remote login   --url https://notes.example --context work
ferrobase remote status
ferrobase remote context list | use <name> | remove <name>
ferrobase remote logout

ferrobase remote record list   notes/notes --where '{"done":{"_eq":false}}' --order=-created_at --limit 50
ferrobase remote record get    notes/notes <id>
ferrobase remote record create notes/notes --data @note.json      # @- reads stdin
ferrobase remote record update notes/notes <id> --data '{"done":true}'
ferrobase remote record delete notes/notes <id> --yes
ferrobase remote record batch  --data @ops.ndjson

ferrobase remote call  notes.archive --data '{"id":"…"}'
ferrobase remote route GET /api/notes/export --output notes.csv
ferrobase remote route POST /api/notes/import --body @notes.csv --content-type text/csv
ferrobase remote file  upload cover.png | download <id> --output cover.png

ferrobase remote run notes export --format csv --output notes.csv   # a package command
ferrobase remote run-status <key>                                  # the result of a run after a cut connection
ferrobase remote describe --json
```

- The group `remote` keeps a clear line: a command with `remote` never opens a data directory, and a command without it never opens a network connection to an app server as a user.
- The code is in a new library crate, `ferrobase-remote`, with no dependency on the server crates. Then the small program of section f can use it without the server.

Alternatives:

| Form | For | Against |
|---|---|---|
| **`ferrobase remote …` (recommended)** | No conflict with `package`, `backup`, `files`, `auth` of today | One more word |
| `--url` or `--context` on the present commands | Short; one command for local and remote | Most present commands have no remote form. An operator who forgets the flag changes the local data, or the reverse |
| A second program only | Small; clear | A second download for a person who has `ferrobase` already |

### b. Contexts, sign-in and storage

**Contexts.** One TOML file in the configuration directory of the user holds the name, the URL and the user of each context. It never holds a credential.

| System | Directory | Credential |
|---|---|---|
| Linux | `$XDG_CONFIG_HOME/ferrobase`, else `~/.config/ferrobase` | Secret Service, else a file with mode 0600 |
| macOS | `~/.config/ferrobase` | Keychain, else a file with mode 0600 |
| Windows (step 5) | `%APPDATA%\ferrobase` | Credential Manager only. Mode 0600 has no meaning there, so the first version refuses the file store |

**Order of choice.** The first that is present wins:
1. `--context <name>`: the URL and the stored credential of this context. The client ignores `FERROBASE_REMOTE_TOKEN` and says so on stderr.
2. `FERROBASE_REMOTE_URL` with `FERROBASE_REMOTE_TOKEN`. One without the other is a usage error.
3. `FERROBASE_REMOTE_CONTEXT`.
4. The current context of the file.

So a token from the environment never goes to the URL of a stored context.

**For an agent or CI, no file is necessary.** `FERROBASE_REMOTE_URL` and `FERROBASE_REMOTE_TOKEN` make a context for one process. The client never reads a token from an argument, because other users of the machine can read arguments.

**Sign-in, step 1 (works with the auth of today):**
- `login --token-stdin` stores an API token that the user made in the app.
- `login --email <e> --password-stdin` calls R2, asks for no input, then calls R30 and ends the session. With a second factor, the code comes from `--mfa-code-stdin` or a second line of stdin.
- A new local command `ferrobase auth api-token create --data <dir> --user <u> --scope read --expires-in-days 30` makes the first token with no app screen. It gives a little more power than today. `auth token --refresh` already gives a session for each user, but a session ends after 180 days at most (1c:224). So this command requires an end date, at most 180 days away, and has no "never". It writes the event `api_token.created` with the uid of the operator as the actor.

**What an agent with no browser needs.** Before step 4, it needs one of these: a password, a token that a person made in the app, or a token that an operator made with access to the data directory of the server. An agent with none of them cannot sign in, and this is intended. Step 4 does not change this: a person approves the code.

**Sign-out.** Today a token cannot revoke itself, so a sign-out could only forget it. The token would stay valid for 90 days, and repeated sign-ins would fill the limit of 50 live tokens. The design:
- A new route `DELETE /api/auth/tokens/current` revokes the credential of the request and no other. It takes no id. It needs a new value in `ApiTokenUse` that accepts each live API token with each scope. App passwords, sessions and impersonation do not use it.
- This is a narrow exception to 1c:824 ("cannot change credentials"). A stolen token can then end itself, which does no harm to the user other than a new sign-in.
- The route also closes the sockets of the token and writes `api_token.revoked`, as R31 does.
- **`GET /api/auth/tokens/current`** describes the credential of the request and no other: the id and the email of its user, its id, name and kind, the scopes, and the two times `createdAt` and `expiresAt`. It never gives the secret. No route gives this today: R6 `/api/auth/me` has no scopes and no end date (`MeView`, crates/ferrobase-auth/src/account.rs:62-73) and needs `read`, and R29 refuses a token. The new route accepts each scope, so a token with only `write` can use it too.
- `login`, `status` and `logout` use this route. With a server that does not have it, or with no connection, `status` gives `user`, `scopes` and `expiresAt` as null and says so on stderr. It never guesses them.

| Credential | `remote logout` |
|---|---|
| Made by `login` (password or device) | Revokes it on the server, then deletes the local copy |
| Pasted with `--token-stdin` | Deletes the local copy only, because another program can use the same token. It says so, and names the end date. `--revoke` revokes it also |
| From the environment | Changes nothing and says so |

- If the server cannot be reached, `logout` keeps the local copy and gives exit code 8. `--local-only` deletes it without a revoke and warns that the token stays valid.
- A new `login` for a context first gets the new credential, and then revokes the old one if `login` made it. So repeated sign-ins do not fill the limit.
- `context remove` does the same as `logout` first.

**Sign-in, step 2 (the first part of G7):** a device grant as in RFC 8628.

1. The client asks for a code with a client name and scopes. The server gives a device code, a short user code, a URL and an interval.
2. The client prints the URL and the user code on stderr, and polls.
3. The user opens the URL, signs in, and sees the client name, the scopes, the address of the client and the time.
4. An approval needs step-up, as R30 does. Then the next poll gives the credential one time.

- The credential is a row of `_api_tokens` with a new `kind`, such as `device`. It has the life, the scopes and the check of an API token. The list, the limit and the revokes must include the new kind, because their queries name `personal` only today.
- Alternative: a session with a rotating refresh token. It is worse here. Refresh tokens rotate, and the use of an old one ends the session. Two processes of one agent that refresh at the same time can cause this.
- The page for the approval belongs to the app, because 1c gives all auth pages to the app. Ferrobase gives the routes, a client helper, and a setting for the URL, as `auth.urls.oauthReturn` does (1c:934).
- The wire format follows RFC 8628 from the start (`authorization_pending`, `slow_down`, form bodies). Then G7 can add other clients with no second format.

**What stays in G7:** registered clients of third parties, the code grant with PKCE, a consent record for each client, and scopes for each package or collection. Steps 1, 2 and 3 below need no part of G7.

**Storage of the credential.** The keychain of the system comes first. The file is the fallback on Linux and macOS, with a warning on stderr that names the path.

On a server with no keychain, the file is the usual result. `--token-store file|keychain` makes the choice explicit. The workspace has no keychain crate today, so this adds a dependency (question 10).

### c. Data commands and their transport

**Alternatives for the transport:**

| Form | For | Against |
|---|---|---|
| **A small HTTP API (recommended)** | Usable with `curl` and from each language, with no Ferrobase program. Has its own version. Can have a page cursor. Is a normal request for proxies and logs. Is planned already (2b:47) | A new public API to keep. **A second path to the data**, listed below. Each later data feature must decide if it is in both paths |
| The client speaks the sync protocol | No second path: rules, scopes, limits and guards stay in one place. Scripts can use it through the command line. Calls work as they are | A Rust client must be written. A change of the protocol version stops each older client, unless the server serves a range of versions. A page cursor needs a new frame. Other languages need the program |
| Each package writes routes | No core change | Each app writes the same list, filter and page code |

**The cost of each form, in more detail:**

- **HTTP.** The new path must do again what the socket does: the check of the caller and its scope, the rule for plain HTTP, limits for each user, the run of guards and `before` hooks, the map of errors to codes, and the log. Each one can differ from the socket by mistake. To prevent this, the routes call the same service functions, and one set of tests runs against the two paths.
- **Socket.** A client for commands is much smaller than the TypeScript client: it needs no live data, no queue and no store. It needs `hello`, `sub`, `snapshot`, `unsub`, `write`, `call`, and their answers and errors. The types of the protocol must become usable in the two directions. The size was not measured.
- **Versions.** Only a new protocol version breaks an older client, not each server upgrade. The versions changed often until now. The owner could decide that the server serves the last versions for the frames that commands use. Then this argument against the socket becomes weak.
- **Why HTTP is still recommended.** The HTTP API is planned in any case, other programs can use it, and page cursors fit it. If the owner wants only the command line and no public data API, the socket is a correct choice and has less risk for the rules.

**The API.** All paths are below `/api/ferrobase/v1/`. The name `ferrobase` is already reserved for packages (crates/ferrobase-data/src/names.rs:133), so no package loses a path. The word `core` is a bad choice, because `free-core-name.md` makes it free for packages.

| Request | Scope | Function below it |
|---|---|---|
| `POST records/query` with collection, `where`, `orderBy`, `limit`, `cursor`, `fields` | read | a page form of `query_ordered` |
| `GET records/<address>/<id>` | read | `get_for_user` |
| `POST records/aggregate` | read | `query_aggregate` |
| `POST records/write` with a list of ops, an `Idempotency-Key` header, and optional `dryRun` | write | the write of a client on the socket (`write_batch`, crates/ferrobase-sync/src/server.rs:2346), with its guards and hooks. `write_keyed` alone does not run the guards and the session of server code |
| `POST call/<package>.<name>` | as the function | the call service of the socket |
| `GET commands/runs/<key>` (section d) | each scope; only the runs of the same user | the run record |
| `GET describe` (section e) | each scope | the registration table and the schema |
| `GET /api/auth/tokens/current` (section b) | each scope | the row of the token |
| `DELETE /api/auth/tokens/current` (section b) | each scope | the revoke of R31 |

- **Collections.** An address is `notes/notes`, or `users` for a core collection, which has no package (README.md:4147). So `<address>` has one or two parts: `records/users/<id>` and `records/notes/notes/<id>`.
- **Each route states its scope.** The present check takes the scope from the method: `GET` needs `read`, all others need `write` (`caller_with`, routes_http.rs:498). With this check, `POST records/query` and a read function would need `write`. The new routes must give the scope themselves. The route that signs file URLs already has this problem and passes `GET` on purpose (files_http.rs:400-402).
- **The rules are the rules of the socket.** The API uses the same functions with the same user, and must not have a rule of its own.
- **The answer of a write is a new thing, and it must go through the read rules.** The socket answers a write with `seq` only (server.rs:4252-4300). The write path can give records, but they are the raw stored rows (`stored_record`, database.rs:2207; `read_row`, :1564), with no row rule and no field rule. **The API must never send them.** They can hold a field that the caller cannot read, a value that a hook wrote, or a row that the caller can write and not read.
  - The answer is `seq`, `ids` and `records`. `ids` has the id of each op, in order.
  - `records` has one entry for each insert and update. The server reads each one after the commit with `get_for_user`, as `GET records/<address>/<id>` does. A row that the caller cannot read is `null`.
  - The read comes after the commit, so it can show a later write of another user. The help text says so.
- **A repeat of a key gives the same `seq` and `ids`.** The key stores only the number, and a repeat has no records (crates/ferrobase-data/src/session.rs:563-570). The ids come from the ops of the request, or from the key when the server made them. `records` is read again, so it shows the state of now, and `null` for a row that is gone. A stored refusal gives the same refusal again.
- **The filter language is the one of `sub`.** There is no second language.
- **Query is a POST**, because a filter can be longer than a URL and can hold private data that an access log keeps.
- **Pages.** The server adds `id` as the last order term. A cursor holds the order values and the id of the last row, and a hash of the collection, the filter and the order. A cursor with another query is `invalid_cursor`.
- The server makes the range of the cursor itself, as `query_window` does (database.rs:7159), because a client filter cannot compare some kinds. A field with a read rule sorts by its masked value, also in the cursor.
- **Pages are not one snapshot.** A row that changes its order value between two pages can appear two times or not at all. The help text says so. An export that needs one state is a package command.
- **Ids.** The command line makes the id of a new record. For `curl`, the server can make it, as 2b:72 permits. Then the answer has the id, and the server must keep the id with the idempotency key, so that a repeat gives the same id.
- **Dry run.** `dryRun` does each step of a real write in the same order (README.md:4291): the types, the rules, the guards, the `before` hooks and the `beforeCommit` hooks. Then it rolls back in place of the commit.
  - The `beforeCommit` hooks are necessary: they can refuse the write or write other records. Without them, a dry run could show success for a write that fails.
  - `after` hooks do not run, and a job that a hook enqueues in the transaction goes with the rollback.
  - The answer has `dryRun: true`, `ids`, `records` and no `seq`. The server reads `records` in the open transaction, before the rollback, with the same read rules (`get_on` in server_read.rs:164 can read there).
  - It is not a promise: another write can come between.
  - It holds a write runtime and the writer as a real write does, so it counts in the same limits.
- **A dry run has no key.** `dryRun` with an `Idempotency-Key` is `invalid_request`, and `--dry-run` with `--idempotency-key` is a usage error. The reason: the server stores the refusal of a guard under the key, outside the write transaction (`store_refusal_for`, database.rs:8272; server.rs:2379). A rollback does not remove it, so the later real write would get the answer of the dry run. The code of the dry run must not call this function.
- **Upsert, live queries and offline writes stay out.** They are the work of the sync client.
- **An RPC call over HTTP** has the limits of a socket call and runs at most one time. The client never repeats it. A key for calls is out of scope: the socket has none, and a function that must be safe to repeat takes its own key in `args` (README.md:4096). An agent that needs a safe repeat uses a package command. A dry run of a call or a route is out of scope also, because neither one declares its effect.

**Rules for agents, for all remote commands:**
- stdout has the result only. Notes, warnings and progress go to stderr.
- `--json` always gives exactly one JSON document.
- `--ndjson` gives a stream. It exists only for `record list --all` and for `run`. The last line is always `{"end":…}` or `{"error":…}`, so a cut stream is visible. `--all` with `--json` is a usage error that names `--ndjson`.

| Command | Lines before the last | Last line on success |
|---|---|---|
| `record list --all` | `{"record":…}` | `{"end":{"format":1,"count":n}}` |
| `run` | `{"out":"…"}`, `{"note":"…"}`, `{"progress":{…}}`, `{"file":{"id","name","size","path"}}` | `{"end":{"format":1,"value":…,"run":"<key>"}}` |

- With `--json`, an error is one document on stdout: `{"error":{"code","message","hint","status","requestId"}}`. This is one form for all remote commands. The older commands keep their forms.
- **Usage errors have the same form** with the code `usage` and exit code 2. Today clap prints text and ends the process. The group `remote` must take the error of clap and look for `--json` in the arguments itself, because the parse did not succeed.
- The client never asks a question. A delete without `--yes` stops with the code for "needs a decision".
- `record list` without `--all` gives `nextCursor`. It never cuts a result with no sign.
- A create without an id gets one from the client. For a real write, the client also makes the idempotency key and prints both in the error of an uncertain result. `--idempotency-key` lets an agent send the same write again after a crash.
- The client repeats a read and a keyed write after a network error. It obeys `Retry-After`. It repeats no other request. For a command with a key (section d), it reads the run record.
- `route` takes a body with `--body <text>`, `--body @file` or `--body @-`, and `--content-type`. A file goes as a stream. The scope is the one of the method, as today.

**The JSON of a success.** Each document has `"format": 1` and these keys:

| Command | Keys |
|---|---|
| `record list` | `records`, `nextCursor` (null at the end) |
| `record get` | `record` |
| `record create`, `update` | `seq`, `id`, `record` (null if the user cannot read the row) |
| `record delete`, `record batch` | `seq`, `ids`, and for `batch` also `records` |
| Each `record` write with `--dry-run` | The same keys with no `seq`, and `dryRun: true` |
| `call` | `value` |
| `run` | `value`, `files` (`id`, `name`, `size`, `path`), `run` (the key) |
| `run-status` | `run`, `command`, `state` (`running`, `ended`, `cut`), and `end` with `value` or `error` |
| `route` | `status`, `contentType`, and `body` or `path` |
| `file upload` | `file` (`id`, `name`, `size`, `type`) |
| `file download` | `file` (`id`, `name`, `size`, `type`), `path`. With `--output -`, stdout has the bytes, and `--json` is a usage error |
| `status`, `login` | `context`, `url`, `user`, `scopes`, `expiresAt` (from `tokens/current`), `source` |
| `context list` | `contexts` (`name`, `url`, `user`, `current`) |
| `context use` | `context` |
| `context remove` | `context`, `revoked` |
| `describe` | The document of section e |
| `logout` | `context`, `revoked` |

**Version rule.** A new key can come at any time, and a reader must ignore keys that it does not know. A removed key, or a new meaning, is a new `format`. Then `--json-format 1` gives the old form for at least one year. The error document follows the same rule.

**Exit codes.** Code 3 has a meaning today, so the table of the test case (3 = sign-in) cannot be copied:

| Code | Meaning |
|---|---|
| 0 | Success |
| 1 | Failure with no other class |
| 2 | Usage error |
| 3 | Needs a decision, such as `--yes` (the meaning of today) |
| 4 | Not signed in, or the credential ended |
| 5 | Not allowed, or a scope is missing |
| 6 | Not found |
| 7 | Refused: not valid, a conflict, or `reject` of server code |
| 8 | Not available: network, limit, or server error. Try again later |
| 9 | The result is not known: the connection ended after the request was sent |

The alternative keeps the table of the test case for the group `remote` only. Then code 3 has two meanings in one program. An agent that needs more detail reads `error.code`.

### d. Package commands

**Where the declaration is.** This is the main choice:

| Form | For | Against |
|---|---|---|
| **`commands.define` in server code (recommended)** | One source for the declaration and the handler, so they cannot differ. Typed arguments. Follows the pattern of `rpc.define` and the principle of Packages-4:132. The registration table gets one more kind | No list without a load of the code: not in an install plan, not for a stopped server. A reader of the package must run it or read the code |
| A key `commands` in the manifest, and a handler in server code | Readable with no code run: an install plan, a catalogue or a packaging step can show the commands. The manifest already declares `config`, `client.nav` and `client.settings` | Two places, which the load must compare. Goes against the principle of Packages-4:132. A package with the key needs a newer `ferrobase` in `peerVersions` |
| A mark on `rpc.define` (`{ command: {…} }`) | Smallest change | An RPC result has 1 MiB, no stream, no files and no exit class |

Packages-4:132 names hooks, routes, jobs, registries and listeners. It does not name commands, so it does not forbid the manifest form. It gives the principle: what server code registers is not in the manifest.

The recommendation departs from the words of the task ("declared in its manifest"). The choice is close. A user of a remote command has a running server, and there the two forms give the same result. If the owner wants the list in an install plan or with no code run, the manifest form is correct, and the rest of this section does not change.

```ts
import { commands } from 'ferrobase:server'

commands.define('notes.export', {
    summary: 'Write notes to a file',
    help: 'Longer text in Markdown, with examples.',
    scope: 'read',                       // 'write' is the default
    args: {
        folder: { type: 'id', required: true, positional: true, help: 'The folder' },
        format: { type: 'enum', values: ['csv', 'json'], default: 'csv', help: 'The form of the file' },
        title: { type: 'text', help: 'A title; @file reads it from a file' },
    },
    effect: 'none',                      // 'none' | 'change' | 'destroy'
    dryRun: false,                       // true: the handler reads ctx.dryRun
    async run({ args, db, user, out, fail }) {
        out.progress({ done: 0, total: 200 })
        await out.file('notes.csv', stream)
        return { notes: 200 }
    },
})
```

- **Name.** `<package>.<command>`, with the name of this package, as for `rpc.define`. The client shows it as `remote run <package> <command>`. A package cannot hide a built-in command, because all package commands are below `run`.
- **Context.** `user` and `db` have the meaning of `RpcContext`: the caller and the rules of the caller. `ctx.admin.db` is there also, as in a route.
- **Arguments.** The types are text, integer, number, boolean, enum, id, date, JSON, file, and a list of one of them. The client changes the arguments to JSON. **The server checks them again**, because each program can send the request.
- **`scope` and `effect` must agree.** `scope: 'read'` needs `effect: 'none'`. Another pair refuses the bundle.
- **`effect: 'destroy'`** makes `--yes` necessary in the client. It is a protection against errors, not a security limit.

**What a read command can do.** `ctx.db` refuses a write with a `read` token. But `ctx.admin.db`, `kv`, `jobs`, `mail` and `push` do not look at the token. Without more work, a "read" command could change data and send mail for an agent that has only `read`. The choices:

| Form | For | Against |
|---|---|---|
| **The server enforces it (recommended)** | `read` is a promise that an agent and its owner can use | New work in each host function. A read command cannot count its uses or fill a cache in `kv` |
| The package is trusted, and the docs say so | No work. The same as `rpc.define` and routes today | The word `read` in `describe` and in the sign-in is only a claim of the package |

- **The rule of the enforced form.** A run is read-only if the command has `scope: 'read'`, or if it is a dry run. The scope of the token does not matter: a token with only `read` cannot start any other command. In a read-only run, the server refuses each of these with the code `read_only_call`:
  - a write through `ctx.db`, `ctx.admin.db` and `db.as`, and raw SQL that writes;
  - `kv.set` and `kv.delete`, `jobs.enqueue`, `files.put` and `files.delete`;
  - `mail.send`, `push.send`, a publish on a channel, and the issue and the use of a code;
  - `tokens.sign`. It writes nothing, but it makes a signed token that lives for up to 30 days and cannot be revoked (client/src/server.d.ts, `tokens`). A public route that writes could accept it later. `tokens.verify` stays permitted. For the same kind of reason, `files.url` stays permitted: its URL only reads.
- `fetch` can change another system, and the server cannot see this. The first version refuses it in a read-only run. A later option can permit it, and `describe` must then show it.
- `out.file` stays permitted: the server stores a temporary file of the caller, which goes after 24 h.
- The mark belongs to the run, not to the package. Code of another package that the command calls has the same mark.
- **Functions and `GET` routes have the same gap today.** The same rule for them changes present behavior, so it is a separate decision (question 3).
- Rust packages run no JS host function. A command of a Rust package is trusted, or it is out of scope for the first version.
- This stops mistakes, not hostile code, in the sense of README.md:1313.

**Rights and grants.** A command runs with the rights of its package. The grants `fetch` and `sql` apply as in a route: without the grant, the call gives `capability_missing`. The scopes of the caller never add a grant.

A related question is open: question 4 of `package-imports.md` asks if an exported server function runs with the rights of its own package. That brief recommends yes, and **the owner has not answered it**. If the answer is yes, a command that calls a function of a peer uses the grants of the peer for `fetch`. The read-only mark above does not depend on the answer.

**Dry run.** A command with `dryRun: true` gets `ctx.dryRun`. The server makes such a run read-only, so a handler that forgets the check fails and changes nothing. `--dry-run` for a command without `dryRun: true` is refused with `dry_run_not_supported`, and nothing runs. A dry run sends no `Idempotency-Key` and makes no run record, and the two together are refused, as for records. Thus a later real run never gets the result of a dry run. A command with `effect: 'destroy'` and no `dryRun` gives a warning at the build.

**From a command to a request.** `POST /api/ferrobase/v1/commands/<package>/<command>` with a JSON body. The answer is a stream of JSON lines:

| Event | The client does |
|---|---|
| `{"t":"out","text":…}` | Writes text to stdout; with `--json`, puts it on stderr |
| `{"t":"note","text":…}`, `{"t":"progress",…}` | Writes to stderr |
| `{"t":"file","id","name","size"}` | Downloads the file to `--output` |
| `{"t":"end","ok":true,"value":…}` | Exit 0; with `--json`, `value` is the document |
| `{"t":"end","ok":false,"class":…,"error":{…}}` | The exit code of the class |

- **Exit codes.** A handler gives a class (`refused`, `not_found`, `not_allowed`, `unavailable`, `failed`) and a `reason` of its own. It cannot give a number. Thus the table of section c stays true for all packages.
- **No `end` line** means a cut connection: exit 9 for a command that changes data, and 8 for `effect: 'none'`.
- **A safe repeat.** The client sends an `Idempotency-Key` with each command that changes data. `--idempotency-key` sets it. The server keeps a run record for the user and the key: the command, a hash of the arguments, the state, and the `end` event. The record belongs to real runs only. The server never starts a second run for one key:

| State of the first run | Answer to the same key |
|---|---|
| Running | `run_in_progress`, exit 8 |
| Ended | The stored `end` event, with the same exit code. Text and progress are not sent again |
| Cut by a stop of the server | `unknown_outcome`, exit 9. The handler can have done a part of the work |
| Other arguments | `key_reused`, as for a write |

- `GET commands/runs/<key>` and `remote run-status <key>` read the record. So an agent with exit code 9 asks for the result first. The record stays for 7 days, as a write key. A value above 64 KiB is not stored; the record then says only that the run ended.
- The first word of a core table must be a reserved package name (names.rs:115-119). `_package_runs` fits, because `package` is reserved.
- **Input files.** The client uploads each file with `POST /api/files` first and sends the ids. An upload needs the scope `write`. **So a command with an argument of type `file` must have `scope: 'write'`**, and another pair refuses the bundle. A read command takes the content of a small file as text with `--title @file`, inside the 1 MiB of the body. A stream as the body of a read command can come later. **The server must check that the caller owns each id before the handler runs.** `files.get` in server code has full authority, so a handler could otherwise read the file of another user for the caller. Files that no record keeps go after 24 h, as today.
- **Output files.** The server stores the file for the caller and gives its id. One file as the only result can also be a direct stream. The client uses a name from the server only as a default name in the current directory. It removes each path part and never replaces a file without `--force`.
- **Stdin** is `-` for an argument of type `file`, and `@-` for text.
- **Long work.** A command has the limits of a `stream` route (10 min) and holds a place of the shared threads. Longer work goes in a job. `out.operation(jobId)` ends the request with an operation id, and `remote operation wait <id>` polls. The poll continues over a restart of the server. `jobs.define` has no progress and no result that a caller can read today, so this needs a small record of its own. It can come after the first version.

### e. Discovery

`GET /api/ferrobase/v1/describe` gives one JSON document. `ferrobase remote describe --json` prints it.

- It has the key `format` with the version rule of section c, the server version, the user and the scopes of the caller, and the limits that a caller must know.
- It lists collections (fields, relations), routes (method, path, stream), functions (name, scope) and commands (all of section d).
- **It is the user part of the introspection endpoint of sub-project 7** (Design:493), not a second one. The admin part adds rules, configuration keys, registries, listeners, jobs and grants, for a superuser with the scope `admin`.
- Routes and functions have no argument types today. The document names them and says that the arguments are not described. A package that wants an agent to use a function defines a command.
- It is not a permission list. A command in the list can still be refused for this caller.
- `--help` of `remote run <package>` uses the same document. The client keeps a copy for each context, with an `ETag`. An unknown command makes the client read the document again before it fails.
- **It needs a credential.** Before the first sign-in, `--help` shows only the built-in commands and says that package commands show after a sign-in. This is also true for a program with a brand.
- **Offline**, the client uses its copy and says how old it is. After `logout`, the client deletes the copy.
- A public description is not recommended: it shows each visitor which packages the server has.

| Moment | `commands.define` | Manifest |
|---|---|---|
| Signed in | Complete | Complete |
| Signed out, or offline with no copy | No package commands | The same, because the manifest is on the server |
| A branded program that lists the commands before a sign-in | The release must take the document from a test server and put it beside the brand file | The packaging step can read the manifests with no server |
| Install plan | No | Yes |

So the manifest is better for a branded program before a sign-in, and only a little.

- `--collection`, `--package` and `--summary` make the output smaller, because an agent pays for each line that it reads.

Alternative: an OpenAPI document. It describes routes well. It does not describe collections with rules, or commands with files. The admin API gets one by the main design. The two can both come from the same Rust types.

**MCP, an option and not a commitment.** A command has a name, a summary, typed arguments, an effect and a JSON result. An MCP tool needs the same parts. So an MCP endpoint could make one tool for each command and a few tools for records. For this, keep two rules now: argument types must have a JSON Schema form, and `effect` must be a field and not only text in the help.

### f. Own command name for an app

| Form | For | Against |
|---|---|---|
| A shell script that calls `ferrobase remote` | No work in Ferrobase | Help and errors show the wrong name. The user installs a large server program |
| **A small client program with a brand file (recommended)** | One generic build for all apps. Small. Can run where the server cannot | Ferrobase releases a second program |
| The app builds the library crate with its own `main` | Full control | The app needs Rust and a release process for each platform |

- The brand is a small JSON file beside the program or added to it at packaging: command name, configuration directory, prefix of the environment variables, default URL, the text of `--version`, and optionally a copy of the description (section e).
- With a brand, the package commands can move up: `notes-cli export …` in place of `notes-cli run notes export …`. A built-in name always wins, and the full form always works.
- Windows is possible for the small program, because it does not use the auth crate. Not verified by a build.
- A program that is changed after signing loses its signature on macOS. So the brand file beside the program is the safe form.

### g. Operator commands over the network

The admin API of sub-project 7 owns them. This brief only gives the split, so that steps 1 to 4 do not block it:

| Work | Remote? | Reason |
|---|---|---|
| `backup now`, `backup list` | Yes | Safe with a live server; already control ops |
| `package list`, `package ops`, `package grants` | Yes | They only read |
| `package install`, `upgrade`, `downgrade`, `uninstall` of an npm package | Yes, later, with `dryRun` and an operation id | `_package_ops` already holds the state. The connection can end during the swap, so the client must poll |
| The same with a local path | No | The path is on the disk of the server |
| Users, sessions, events, settings | Yes, through the routes of 1c | The routes exist. Those with step-up do not accept a token |
| `backup restore`, `data new-id`, `files migrate-store` | No | They need a stopped server (README.md:3831, 3217) |
| Master key, `reset-secrets`, first superuser | No | They are the way back when no sign-in works. A network form would weaken it |
| Package operations in an org of a shard | No | The supervisor does them: `package_ops_supervised` (README.md:4841) |

The commands go below `ferrobase remote admin …` and need the scope `admin`. A sign-in never asks for this scope by default.

### h. Security

- **Transport.** The client refuses a plain `http` URL before it sends a credential, except for a loopback address. The server refuses it also.
- **One credential, one origin.** The client sends the credential only to the origin of its context. It does not follow a redirect to another origin. A URL in `route` must be a path.
- **A token from the environment** goes only to `FERROBASE_REMOTE_URL` (section b).
- **Scopes.** The default of a sign-in is `read` and `write`. `--read-only` asks for `read`. An agent that only reads must get only `read`.
- **A command has the rights of its server code**, not less. `ctx.admin.db` gives full authority to a command, as to a route.
- **The limit of `read`.** With the enforced form of section d, a token with `read` cannot change data with records or commands. It is not complete: a function with `scope: 'read'` and a `GET` route can still change data through `ctx.admin.db`, as today. The docs must say this until question 3 decides it.
- **Text from the server is data.** Records, help and notes can hold control characters. The client removes them for a terminal. With `--json`, the encoding makes them safe. The docs must tell agents that a record can hold text from other users and is never an instruction.
- **Device grant.** An attacker can send a user a code of the attacker. The page must show the client, the address, the time and the scopes, and must not approve from the link alone. A code lives 10 minutes and works one time. Wrong user codes are limited for each address and each user.
- **Secrets in output.** The credential is never in a log, an error, `status` or `--verbose`.
- **Audit.** `_auth_events` already has a token id, an address and a user agent (schema.rs:119-122). Making, approving and revoking a credential go there. A data write by a token is not recorded there today, on the socket also. The new API writes a log line with the user, the token id, the command or collection, and the result, but not the arguments. The run record of section d is a second trace for each command that changes data.
- **Limits.** The API needs its own limit for each credential, because one agent in a loop must not use all route places. The right number is not known.

### i. Steps

Each step is useful alone:

| Step | Content | Needs | Useful result |
|---|---|---|---|
| 1 | Crate, contexts, token sign-in, revoke of the own token, `auth api-token create`, HTTP API for records and calls, files, routes, exit codes, JSON forms | One decision: this is the HTTP API of 2b:47 | Agents and CI read and write data, and call routes and functions |
| 2 | Package commands with run records and the read-only mark. `describe` with its part `commands`, and `--help` from it | 1 | Apps replace their feature commands with TypeScript |
| 3 | The other parts of `describe`: collections, routes, functions, limits | 1 (the document of 2 if it exists) | An agent learns the whole app from one command |
| 4 | Device grant | A page in the app | A person signs in with a browser, also with an external provider |
| 5 | Small client program with a brand | 1 | An app ships its own command |
| 6 | `remote admin` | The admin API of sub-project 7 | An operator works with no shell on the server |

- Step 1 can be split again: the server API first, then the client. The API is useful with `curl`.
- `describe` starts in step 2 with `commands`, because the client must know the arguments of a command. Step 3 adds the other parts to the same document.
- Step 4 does not depend on steps 2 and 3. It can go in parallel, and a team that needs browser sign-in can put it second.

## 3. Files to change

**Step 1**
- `crates/ferrobase-remote/` (new): contexts, credential store, HTTP client, output, exit codes, commands.
- `crates/ferrobase/src/main.rs`: one variant `Remote`, which gives its arguments to the crate. `auth_command.rs`: `api-token create|list|revoke`.
- `crates/ferrobase-auth/src/control.rs`: ops `api_token.create`, `.list`, `.revoke`; `api_tokens.rs`: a create path for the actor of the control socket. `http/mod.rs` and `http/token_routes.rs`: the two routes `tokens/current` and a new value of `ApiTokenUse`. 1c design section 22: the exception.
- `crates/ferrobase/src/data_http.rs` (new): the routes of section c. `routes_http.rs` (`caller_with`, :498) gives the caller check, with the scope as an argument in place of the method; `calls_service.rs` gives the call. `http.rs` and `dev/session.rs` (:1954-1958) mount the routes for `serve`, `test-server` and `dev`.
- `crates/ferrobase-sync/src/server.rs`: `write_batch` (:2346) is private. It must become a function that the HTTP routes can call too, in a file of its own, with the error map of a write (`write_failure_body`, :2394). The socket then calls the same function.
- `crates/ferrobase-data/src/database.rs`, `order.rs`: a page read with a start position, and a write that rolls back for a dry run, with a read before the rollback.
- `Cargo.toml`: a keychain crate. `README.md`: a new section.

**Step 2**
- `crates/ferrobase-js/src/table.rs` (a kind `Command`), `server_module.js`, a new `commands.rs` beside `rpc.rs`.
- `client/src/server.d.ts`: `commands.define` with types from `args`.
- `crates/ferrobase/src/commands_http.rs` (new): argument check, file check, event stream, run records in a new core table.
- `crates/ferrobase/src/describe_http.rs` (new), with the part `commands`.
- The host functions of `crates/ferrobase-js/src/` (data, `kv`, jobs, files, mail, push, channels, codes, tokens, fetch): the read-only mark.
- For the manifest form also: `crates/ferrobase-packages/src/manifest.rs`, `client/src/manifest.ts`.

**Step 3:** `crates/ferrobase/src/describe_http.rs`, which then also reads the compiled schema and `Pool::registrations` (crates/ferrobase-js/src/pool.rs:1475).

**Step 4:** `crates/ferrobase-auth/src/http/` (a new device route file and rows in `mod.rs`), `schema.rs` (a table for open codes), each query that names `kind = 'personal'` (section 1), settings, client helper, 1c design section 22.

**Step 5:** a `main` in `crates/ferrobase-remote`, and `.github/workflows/`.

## 4. Hard to reverse

1. **The HTTP API** below `/api/ferrobase/v1/`. Scripts will use it. A new version can come beside it, but the old one must stay for some time.
2. **The exit codes and the JSON forms**, for success and for errors. Agents and scripts read them. The version rule of section c makes a change possible, but not cheap.
3. **The form of `commands.define`**, and the choice between code and manifest. Each package uses it.
4. **The event stream of a command.** An old client must read a new server. The client must ignore an unknown event type from the first version.
5. **The credential kind and the URLs of the device grant.** Other clients of G7 will use them.
6. **The meaning of `read` for a command.** A later change from trusted to enforced breaks packages. The reverse breaks a promise to users.
7. **The names of the environment variables** and the place of the configuration file.

Easy to change: the names of options, the text output, the storage of credentials, the content of a cursor (it is opaque and short-lived).

## 5. Conflicts with running lanes

| Lane | Overlap | Advice |
|---|---|---|
| fix-f | A large change of `crates/ferrobase/src/main.rs` (log filter); README | Start step 1 after its merge. The change here is one variant |
| mail-2 | `routes_http.rs`, `manifest.rs`, `registries.rs`, README, the 3c and Packages-4 designs. It also adds a function that checks a bearer for a package | Start the server part after its merge. Use its bearer check if it fits, not a second one |
| fix-a and the queued fix items | `ferrobase-data`; the fix items on credentials and on the keys of `package.json` | The page read touches `database.rs`: use a new file for it. The auth ops wait for the credentials item |
| shards-9-2 | `main.rs` flags; `ferrobase-auth/src/control.rs` (a new op) and a closed list of ops that the router can relay | Low risk. The new `api_token.*` ops must not be in the relay list without a decision |
| 2d-3 (after the spikes) | `server.d.ts`, the sync protocol | Medium risk for step 1: it moves `write_batch` out of `ferrobase-sync/src/server.rs`, which this lane will also change. Do this move first, as a small change of its own. With the socket form of question 1, the overlap is large. Step 2 adds a new block to `server.d.ts` |
| Queued: free-core-name | The name `core` | No conflict, because the paths use `ferrobase` |
| Queued: package-imports | `manifest.rs`, `server.d.ts`, `types_command.rs` | A conflict only for the manifest form of question 2 |
| dav-3 | Cargo files | None that matters |

Branches were read by their diff against 9d72e487. Their state can be newer now.

## 6. Owner questions

1. **Is step 1 the HTTP API that 2b:47 plans as its own sub-project?** Recommend yes: one API, designed now, with the command line as its first user.
   - Cost of HTTP: a new public API to keep, and a second path to the data. Caller check, scopes, plain-HTTP rule, limits, guards and log must be equal to the socket.
   - Cost of the socket in place of HTTP: a new Rust client, a new frame for page cursors, and a decision on how long the server serves an old protocol version. Other languages get nothing.
   - Choose the socket if no public data API is wanted now. The choice is not one-sided.
2. **Does a package declare a command in server code or in the manifest?** Recommend server code (`commands.define`), by a small margin.
   - Cost of server code: no list in an install plan or a catalogue, and a branded program needs an extra release step to show the commands before a sign-in.
   - Cost of the manifest: two places that must agree, a check at load, and a newer `ferrobase` range for each package with commands.
   - Packages-4:132 favors server code as a principle. It does not name commands, and the manifest already declares `config`, `client.nav` and `client.settings`.
3. **Is `read` enforced by the server, or a promise of the package?** Recommend enforced for commands from the first version. Then decide separately if functions and `GET` routes follow, because this can break present code. Question 4 of `package-imports.md` (rights of an exported function) is related and is also not answered.
4. **Does the device grant come before the rest of G7?** Recommend yes, as step 4, in the format of RFC 8628. The app makes the approval page. Until then, sign-in uses an API token or a password.
5. **Which exit codes?** Recommend the table of section c, which keeps the present meaning of 3. The test case must then change its codes 3 to 7.
6. **May a token describe and revoke itself?** Recommend yes, with the two routes `tokens/current`. It is a small exception to 1c:824. Without it, a sign-out leaves a valid token on the server.
7. **What are the default scopes and life of a credential from a sign-in?** Recommend `read` and `write`, 90 days as for API tokens, and never `admin` without a flag. An agent with only `read` is one flag away.
8. **Does Ferrobase release a small second program, also for Windows?** Recommend yes for the small program (step 5). Recommend Windows only when an app needs it, because CI has no Windows machine today.
9. **Do operator commands wait for the admin API?** Recommend yes. A second set of admin routes only for the command line would be work to remove later.
10. **Is a keychain crate accepted as a dependency?** Recommend yes, in the client crate only. The alternative is a file with mode 0600 only, and no Windows.
11. **Does the server keep a record of each command that changes data?** Recommend yes, for 7 days, because a safe repeat needs it. It is not an audit log: a package that needs one registers its collections with the record audit log (`audit`).
12. **Can each signed-in user read the description of all collections and commands?** Recommend yes for names, fields and commands, and no for rules, settings and registries. An app with guests could want a setting for it.

## 7. First failing tests

In `crates/ferrobase/tests/` unless another place is named. Each test uses a real server.

**Step 1**
1. `remote_records`: two users with a rule on the owner. `record list` of each user gives only the rows of that user, and `record get` of a row of the other user has exit code 6.
2. `remote_pages`: 25 rows with 10 equal order values and pages of 4. All pages together give each id one time. A cursor with another filter is `invalid_cursor`.
3. `remote_pages_masked`: a field with a read rule orders the list. The cursor and the order do not show the hidden value.
4. `remote_scopes`: a token with `read` that creates a record gets `insufficient_scope` and exit code 5, and no row exists.
5. `remote_idempotent`: the same create with the same key two times makes one row, and the two answers have the same `seq` and `id`. After a change of the row by another user, the repeat gives the record of now.
6. `remote_plain_http`: a URL `http://` with an address that is not loopback is refused, and a listener on that address gets no byte.
7. `remote_redirect`: a server that answers with a redirect to another origin gets the credential; the other origin does not.
8. `remote_token_never_printed`: `status`, an error and the verbose log hold no part of the secret.
9. `remote_json`: for each command with `--json`, stdout is one JSON document with `format`, for success, for failure and for a usage error, with stdin closed. `record list --all --json` is a usage error.
10. `auth_cli`: `auth api-token create` gives a token that works on `/api/auth/me` and writes the event. A user who is not a superuser cannot get `admin`. A missing end date and one after 180 days are refused.
11. `remote_logout`: after `login` with a password and `logout`, a request with the old token is `invalid_token`, and a second token of the same user still works. A pasted token still works after `logout`, and not after `logout --revoke`. A token with only `read` can revoke itself. With the server stopped, `logout` gives 8 and keeps the local copy.
12. `remote_login_again`: 60 sign-ins in one context leave one live token.
13. `remote_ndjson`: `--all --ndjson` ends with `end`. A server that stops in the middle gives an `error` line and exit code 8.
14. `remote_core_collection`: `record get users <id>` works, and `records/query` works with a `read` token.
15. `remote_dry_run`: a create with `dryRun` gives the record after the `before` hook, and no row, no job and no commit exists. A guard and a `beforeCommit` hook that refuse each give the same error as a real write. After a refused dry run, a real write runs the guard again. `--dry-run` with `--idempotency-key` is a usage error, and the server refuses the two together.
16. `remote_same_rules`: one set of cases (rules, field rules, guards, scopes) gives the same result over the socket and over HTTP.
17. `remote_env`: `--context` with `FERROBASE_REMOTE_TOKEN` sends the stored credential. The token of the environment reaches no server.
18. `remote_write_answer_rules`: a create and an update of a row with a field that the user cannot read, and with a value of it that a hook writes, give a record without this field. A user who can create a row and cannot read it gets `null`. The dry run and a repeat of the key give the same two results. No answer has the hidden text in it.
19. `remote_token_current`: a token with only `write` gets its scopes and end date, and `status` prints them. The answer has no secret and names no other token.

**Step 2**
20. `package_commands_load`: a second command with one name, the name of another package, an argument type that does not exist, a `file` argument with `scope: 'read'`, and `scope: 'read'` with `effect: 'change'` each refuse the bundle.
21. `package_commands_args`: a direct request with a wrong type is refused before the handler runs.
22. `package_commands_files`: a request with the file id of another user is refused before the handler runs.
23. `package_commands_exit`: each class gives its exit code. A server that stops before the `end` line gives 9.
24. `package_commands_output`: a file name `../../x` from the server writes no file outside the current directory.
25. `package_commands_read_only`: a command with `scope: 'read'` that writes with `ctx.admin.db`, sets a `kv` key, enqueues a job, sends mail, signs a token or calls `fetch` gets `read_only_call` each time, with a `read` and with a `write` token. Nothing changed.
26. `package_commands_repeat`: the same key two times runs the handler one time and gives the same `end`. Other arguments give `key_reused`. After a stop in the run, the key gives `unknown_outcome`.
27. `package_commands_grant`: `fetch` in a command of a package with no grant gives `capability_missing`.
28. `package_commands_dry_run`: a command without `dryRun` refuses `--dry-run` and does not run. A handler that ignores `ctx.dryRun` changes nothing. A real run after a dry run runs the handler.

**Step 3**
29. `describe_roles`: a member gets collections and commands, and no rule, setting or registry.
30. `describe_refresh`: after a swap that adds a command, a client with an old copy runs the new command.

**Step 4** (in `crates/ferrobase-auth`)
31. `device_grant`: a poll before the approval is `authorization_pending`. The approval needs step-up. The credential is given one time. A disabled user gets none.

## 8. Not verified

- Nothing was run. All statements about behavior come from code and documents.
- The cost of a page read with a cursor on a large table, and if the present indexes serve it.
- If a read rule on an order field lets a caller learn a hidden value from the position of a row in the pages. `query_ordered` uses the masked value, so the expected answer is no.
- The limit for each address or credential that the present HTTP routes have, and the correct limit for the new API.
- The size of a Rust client of the sync protocol. No estimate was made.
- If the write path of the socket can run in a transaction that rolls back, for the dry run, and if all effects of its hooks go with the rollback.
- If the scope table of 1c section 22 is a complete list of the present rights. It gives `read` a `sub` and R6 only, and `write` a `write` on the socket only (1c:816-820). The code is ahead of it: package routes, files, push and calls also use the two scopes (for example routes_http.rs:498). The new routes need rows in that table, and an owner of the table must bring it up to date.
- If each host function can see the read-only mark with a small change. The code `unavailable_here` shows that a refusal by place exists.
- If raw SQL that writes can be refused in a call before it runs.
- The choice and the licence of a keychain crate, and its behavior on Linux with no desktop.
- A build of the client crate for Windows, and the size of the small program.
- If the client crate can use the TLS crate of the workspace with the certificates of the system on each platform.
- The behavior of a held command stream during a swap. A call stays on the old server code (README.md:4102). The same is expected for a command.
- The effect of a proxy that holds back a stream of JSON lines. A regular `progress` event may be necessary.
- If the present step-up works for a user with only an external provider in the approval of a device.
- The state of the lanes after the date of this brief.

**Answers of step 1 (plan `docs/plans/2026-12-21-remote-cli-1.md`, facts B2 to B10 and ruling 30; checked against the built code):**

- **The page read (B2).** The server adds `id` as the last order term: `Collection::order_by` (`crates/ferrobase-data/src/schema.rs:512`) appends `id COLLATE BINARY ASC`, and `select_rows` gives the rows in that order. The pages of `Database::query_page` give each id one time (test P1). The cost on a large table and the use of the indexes are still not measured.
- **A read rule on an order field (B10).** The caller cannot learn the hidden value. The order and the range of the cursor use the masked value (null) with the authority of the user (tests P3 and Q3: with pages of 1, the rows with a hidden value come in the order of null values, and each cursor has null).
- **The rollback of a dry run (B4).** Yes. The `also` step of the writer reads the records in the open transaction and returns an error, so the transaction rolls back after the guards and the `before` and `beforeCommit` hooks. The writer logs nothing for it, stores no key, and wakes no job (test D4).
- **A non-loopback address (B7).** A TCP connection to `0.0.0.0:<port>` reaches a listener on `127.0.0.1:<port>` on Linux and on macOS. So the client refuses `http://0.0.0.0` before a connection, as each host that is not loopback (`insecure_url`).
- **The keychain crate (B9).** `keyring` 3.6.3, MIT OR Apache-2.0, with `apple-native`, `async-secret-service`, `crypto-rust` and `tokio`; no `libdbus`. With no session bus, a call fails at once. With a bus and an activatable Secret Service, or a locked collection, a call can wait with no limit, so the client runs each call on its own thread with a bound of 5 s, and then falls back to the file. On a system with no native store for these features (Windows without `windows-native`), `keyring` 3 uses a mock store that keeps nothing; the client refuses the keychain there with `token_store` (it accepts Linux, macOS, iOS, FreeBSD and OpenBSD). Step 5 must add `windows-native` or keep that refusal.
- **The scope table of 1c section 22 (ruling 30).** No v1 route takes its scope from the method, and each answer that gives data needs `read`: query, get and aggregate need `read`; a write needs `write` and gives `records` only with `read`; a dry run needs `read` and `write`; a call needs `read`, and `read` and `write` for a function of the scope `write`; a download needs `read`; an upload needs `write`; `tokens/current` accepts each scope. So a token with only `write` gets no records, no call and no download, and its writes answer `seq` and `ids` only (owner answer of 2026-12-21). The rows are in 1c section 22 and in the README ("The scopes of an API token").
