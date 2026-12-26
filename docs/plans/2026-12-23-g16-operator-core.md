# G16 Operator Core Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** App screens call operator functions over HTTP as a signed-in user: the permissions, the namespace `/api/ferrobase/v1/operator/`, the caller checks, the step-up grant of API tokens and the key `api.tokenStepUp`, the audit events and the log line, the durable run record with its long-poll, every read function, and the client module `@ferrobase/client/operator`.

**Architecture:** The auth crate owns the rules: the groups and `operator.permissions` (settings), the grants (a private table `_operator_grants`, hashed as API tokens are), the one step-up check of a change (`Auth::operator_step_up`), the operator events and their readers. The data crate owns `_operator_runs` (as it owns `_package_ops`). The binary adds the module `operator_http`: its routes are merged into the v1 router and share its request id, credential limit, body cap and error form; it has its own log line. A run notifier (`RunBoard`, one value of the instance) wakes the long-polls.

**Tech Stack:** Rust (edition 2024), axum, rusqlite, tokio `watch`; TypeScript client (vitest, tsc).

**Base:** branch `g16-2` = `origin/main` at `b0411a6d1` (PR 1, G85, `docs/plans/2026-12-23-g85-build-identity.md`, is merged as #149; also merged since the first draft: #127, #129, #141, #146, #147, #148, #152). Every `file:line` below is of commit `b0411a6d1`; each line is named by its item too. From G85 this plan uses only: `ferrobase_data::BuildIdentity` (fields `app {built_at, commit}`, `packages: BTreeMap<String, PackageBuild {commit, version}>`, `server {version}`; serde camelCase; `BuildIdentity::unknown()`) and `ferrobase_js::Bundle::build: BuildIdentity`.

## Spec

The owner-approved design of lane g16, PR 2 (`.superpowers/g16/operator-core-spec.md`, not committed). Its full text:

> # G16 PR 2: operator core — spec (owner-approved design of lane g16, 2026-12-23)
>
> Goal: app screens (an admin UI built by the app) call operator functions as a signed-in user, through HTTP. PR 2 is the core: permissions, the namespace, the caller checks, the step-up grant of API tokens, the audit events and log line, the durable run record with its long-poll, all READ functions, and the client types. Writes come later (PR 3 settings/secrets/requireMfa, PR 4 package operations and grants, PR 5 backups and restore, PR 6 automatic upgrades).
>
> ## Namespace and transport
>
> - Paths below `/api/ferrobase/v1/operator/`, on the v1 stack of the remote API (#124: bearer, per-credential rate limit, `X-Request-Id`, 1 MiB body cap, error form `{"error": {code, message, …}}`). One log line for each request: target `ferrobase::operator_api`, event `operator_api`, with request_id, user, credential (`token:<id>` or `session:<id>`), route (fixed name), group, status, code, ms. Never a body, value or secret.
> - Client: a new module `@ferrobase/client/operator` with typed functions for each route (PR 2: the read routes, the grant routes, `me`, runs).
>
> ## Permissions
>
> - Groups: `packages`, `grants`, `backups`, `restore`, `settings:<section>` / `settings:*`, `secrets:<section>` / `secrets:*`, `mfa`. Section = the first part of a key (`backup`, `upgrades`, `packages`, `auth`, `mail`, `api`, `pkg.<name>` for package keys).
> - Key `operator.permissions`: maps a role to its groups, e.g. package.json `"ferrobase": {"operator": {"permissions": {"owner": ["packages", "grants", "backups", "restore", "settings:*", "secrets:*", "mfa"]}}}`. Sources: flag, env, .env, configuration file, package.json (owner: yes). NEVER a stored value (no screen can raise its own rights). An unknown group name or a role not in `auth.roles` stops the start (`invalid_config`, names the key and source, not the value).
> - A superuser has every group (owner: confirmed).
> - A caller with no permission for the group gets `forbidden` (403), also through a direct call; the check runs before the body is read. An impersonation session gets `not_allowed` for every operator route.
> - API tokens need the scope `admin` (works only while the user is a superuser, as today) for every operator route. Exception to that: none in PR 2 (non-superuser token users cannot hold `admin`).
>
> ## Step-up
>
> - Reads, dry runs, plans: no step-up. Every change: step-up (`auth.stepUpMinutes`) and, for functions with a plan, the `planDigest` (later PRs).
> - A session does step-up as today (`require_step_up`: the last proof within `auth.stepUpMinutes`, with the second factor for a user with TOTP).
> - **Step-up grant for API tokens (owner amendment of S3):** an API token MAY make operator changes when it presents a step-up grant.
>   - A person in a signed-in session (not impersonation: never) does a normal step-up and asks for a grant: `POST operator/grants {group, fn?, singleUse?, minutes?}` → `{grant, id, expiresAt}`. The grant text is shown one time; stored hashed (as API tokens are); bound to the same user as the token that will use it; scoped to one group (optionally one function); valid at most `auth.stepUpMinutes` (`minutes` ≤ that); optionally single-use.
>   - `GET operator/grants` lists the caller's live grants (no secret); `DELETE operator/grants/<id>` revokes one. A password reset, a disable, a delete, a sign-out-all and a master-key rotation end each grant of the user (same rules as sessions/tokens; follow what API tokens do).
>   - A request carries the token (admin scope, superuser rules as before) plus the grant in a header (`X-Ferrobase-Step-Up: <grant>`). The token user's permissions still apply. A grant of another user, another group/fn, ended, used (single-use) or revoked is `reauth_required` (403) with a reason code.
>   - Grant creation, each use, and each revoke are auth events (`operator.grant.created`, `operator.grant.used`, `operator.grant.revoked`), with no secret.
> - **Key `api.tokenStepUp`** = `required` (default) | `off`, in a new "API" section of the settings. `off`: an admin-scope token whose user holds the operator group may make changes without a grant. Sessions are not affected (they always need step-up). Sources in PR 2: flag, env, .env, configuration file, package.json (deployment value). PR 3 adds its app write (stored source; on the allowlist in group `settings:api`; needs step-up, and a grant cannot change it; applies at once; auth event `operator.settings.api_token_step_up` with old/new value). PR 2 defines the key so that the check is complete; GET settings (PR 3) shows it with its source.
> - PR 2 has no change function except the grant routes, so the step-up check is built and tested through the grant routes and one internal test-only operator change (test-support feature) or the first real change of PR 3 — the planner decides the least artificial way; the check must have tests for: session fresh/stale, TOTP rule, token + grant ok, token + wrong-group grant, token + expired grant, single-use reuse, revoked grant, impersonation, `api.tokenStepUp = off` with token and no grant.
>
> ## Audit
>
> - Each change and each refused attempt (`forbidden`) writes an auth event `operator.<group>.<fn>` (in `_auth_events`, the existing auth event log, #128). Detail: run id, outcome code, dry run never (dry runs and reads write the log line only), the value of a non-secret setting (later PRs), never a secret.
> - Readers (owner S8): a superuser reads every operator event; a role reads the operator events of the groups that it holds. Through R48 / `ctx.auth.events` with their existing filters.
> - Control-socket package operations write the same events, actor `cli:<uid>` (PR 4 wires the package ops; PR 2 adds the event writer and kinds).
>
> ## Runs (the progress channel)
>
> - A private table `_operator_runs`: id (ULID), group, fn, actor (user id or `cli:<uid>`/`system`), credential kind, state (`queued`, `running`, `done`, `done_with_errors`, `failed`, `interrupted`), step, rev (counter, +1 at each change), progress (small JSON), result (JSON, no secret), error code, links (`package_op` id, backup set id), created/updated/ended times.
> - `GET operator/runs/<id>?since=<rev>`: long-poll: answers at once when `rev > since` (or no `since`), else when the row changes, or after at most 25 s with the same row (status 200). The wait is in memory (a notifier), the row is the truth. The number of waiting requests per credential counts against the v1 in-flight limit (16).
> - `GET operator/runs?group&before&limit`: newest first, paged (limit ≤ 100).
> - Who reads a run: its actor; a superuser; a role that holds the run's group.
> - At the start, a run left `queued`/`running` becomes `interrupted` (or copies the mark of its linked `_package_ops` row: `done_with_errors` when that row was committed). The run row survives a restart; its id is the handle that a screen keeps (it is returned first: `202 {run}`).
> - PR 2 has no long work yet; it builds the table, the notifier, the reads and the start-up marking, with tests through a test-support writer.
> - Retention: keep runs 90 days or the last 10,000 (planner checks how `_auth_events` and other logs trim; follow it).
>
> ## Read functions in PR 2
>
> - `GET operator/me` → `{user, groups: [...], stepUp: {validUntil|null}, grant?: {group, fn, expiresAt}}` (for a token with a grant header, the grant's scope).
> - `GET operator/packages` (group `packages`) → the live set: name, version, origin, source kind, grants (asked/granted, as `package.grants`), the G85 build identity (PR 1: `BuildIdentity`), and the server version.
> - `GET operator/packages/ops?before&limit` (group `packages`) → `_package_ops` history (no secret; plan JSON allowed).
> - `GET operator/packages/<name>/grants` (group `grants` or `packages`).
> - `GET operator/backups?from=target|pre-migration` (group `backups`) → as the control op `backup.list`.
> - `GET operator/settings` (group `settings:*` or the section) → each key the caller may see: `{key, value|null, secret, set, source, writable: false (PR 2: no stored source yet), appliesAt}`; a secret shows only set/not set and its source. (`writable` becomes real in PR 3.)
> - `GET operator/mfa` (group `mfa`) → `{requireMfa}`.
> - In an org of a shard: reads work; the later change routes refuse as the control ops do.
>
> ## Security checklist (plan must carry it)
>
> threads and races (notifier wakeups, grant single-use under two concurrent requests: exactly one wins, in one transaction), scope and authority (every route checks the group before reading the body; token `admin` scope; impersonation; grant bound to user), limits (body, page sizes, waiting polls, grant count per user ≤ 50 like tokens, event volume of `forbidden`), durability across restarts (runs marking, grants stored hashed, survive restart; the notifier starts empty), descriptors and temp files (none new expected), fail-closed defaults (unknown group → start fails; missing permission → forbidden; `api.tokenStepUp` default required; an error in the permission read → deny).

## Facts (checked on b0411a6d1)

v1 stack (binary):
- `data_http::PREFIX = "/api/ferrobase/v1"`, `BODY_LIMIT = 1 MiB` (`crates/ferrobase/src/data_http/mod.rs:53,56`). `ApiBackend {database, code, calls}` (`:69-76`). `DataApi` (`:83-94`; `new` `:100-111`, builders `with_files`/`with_limits`/`with_limit_time` `:115-132`) holds the backend source, the caller source, the plain-HTTP rule, the clock, `CredentialLimits` and the request counter (`request_id` → `api-<n>`, `:135-138`; `now` `:140-142`). Each field is private, and `Route` (`:165-…`) is private: a sibling module (`operator_http`) needs `pub(crate)` fields or accessors. The v1 API has no CSRF check (a bearer only, no cookie).
- `router` (`:146-162`) ends with the catch-alls `PREFIX`, `PREFIX/`, `PREFIX/{*rest}` → `unknown` and the layer `finish`; static paths and the root catch-all already coexist (`records/...` beside `{*rest}`).
- One request: `serve` (`:307-320`) → `checked` (`:339-400`): `admit_request` (throttle + plain HTTP, gives the client address), `caller_of` (`:324-333`; with `need = None` any credential), `limits.admit(credential)` (`:352`; 16 in flight, `limit.rs:1-5,52-55`, the `InFlight` guard `:73-82`), then the body (`read_body` `:491-522`), then the work on a blocking thread (`run_held` `:298-304`). `finish_unread` `:525-533`, `credential_of` → `token:<id>`/`session:<id>` (`:471-476`), `rate_limited` `:479-483`, `json_answer` `:535-539`, `log_line` (target `ferrobase::data_api`) `:543-561`.
- `ApiError {status, code, message, field, reason, retry_after}` and `response_of` (500 gets `requestId`) (`data_http/errors.rs:11-91`).
- `RouteScopes` (`ferrobase_js::route_call::RouteScopes`, `crates/ferrobase-js/src/route_call.rs:80-87`) has only `read`/`write`; `api_caller` checks those (`routes_http.rs:588-604`); `refuse` `:472`, `busy` (503 `server_busy`, Retry-After 1) `:477`, `admit_request` `:875-891`, `before(clock, limit, future)` waits on the `Clock` (`:613-622`).
- `Identity {user, kind, mfa, scopes: Option<Scopes {read, write, admin}>, binding: Session|ApiToken, expires_at, mark}` (`crates/ferrobase-sync/src/auth.rs:51-112`); `SessionKind::{User, ApiToken, Impersonation}` (`:9-17`).
- Wiring: `instance.rs:478-492` (backend source from `live.current()` `:481-488`, `DataApi::new(.., AuthRouteCaller::of(&mail), ..)` `:489-492`; `let mail = auth.clone()` `:335`, field `mail: Arc<Auth>` `:108`); dev `dev/session.rs:1989-1998` (`shared.data_source()`, `shared.callers`), `api_backend_of` `:851-854`; the dev auth source is `DevCallers::auth()` (`:910-929`, a `Weak<Auth>` of the backend that runs). (`:484` is the auth of `BackendHooks`, a `test-support` hook: not a source for the routes.) Test router over a scene: `tests/common/files_scene.rs:281-288` (`v1_router`), `send` `:296-299`, `send_from` `:480-…`.
- `TestClock::at`/`advance` wakes each waiter whose time is reached (`ferrobase-data/src/database.rs:230-270`); `Clock` and `sleep_until` (`:194-206`).

Auth crate:
- `admin()` (`ferrobase-auth/src/http/admin_routes.rs:164-196`): a token's `admin` scope works only while the user is a superuser (`api_token_actor`, `api_tokens.rs:507-529`); a session's actor is `actor_of` (`sessions.rs:1089-1110`).
- `require_step_up(&Caller)` (`stepup.rs:340-381`): kind `User` only (else `reauth_required`), live session row, TOTP rule (`mfa_at >= proved_at` for an enrolled user), age `0..=step_up_ms` (`step_up_ms` `:122-124`). `Proof {proved_at, valid_until}` `:105-111`.
- `Caller {user, session, kind, scopes}` (`service.rs:228-237`); `Request {ip, user_agent, browser}` (`service.rs:122-129`); `Actor::{User{id, session, superuser, role, api_token}, Cli{uid}, System, Package{name}}` (`service.rs:79-106`); `Auth::blocking` is `pub(crate)` (`service.rs:619`: the binary uses `ferrobase_log::spawn_blocking`); `Auth::secrets()` `:685`; the extra-ops hook is `pub(crate) fn extra_ops` (`:753-755`), set once (`set_extra_ops` `:745-750`); `ExtraOps::run(actor, op, args)` (`control.rs:359-364`), `unknown_op` is 400 (`control.rs:367-376`).
- API tokens: text `<prefix>_<12 [a-z0-9]>_<43 base64url>` (default prefix `fb_pat`), only SHA-256 stored (`api_tokens.rs:1-5,44-58`); `new_id` (private) `:221-233`; `create_row` counts live tokens against `auth.apiTokens.maxPerUser` (default 50) in the write (`:343-…`); the check compares the hash in constant time (`:461`).
- What ends an API token: a revoke, R5 with `apiTokens` (`Auth::sign_out_all`, `account.rs:392-445`, the token revoke `:412-420`), a disable (trigger `users_auth_change_disabled`, `revoked_at = 0`, `schema.rs:236-245`), a delete or the state deleted (triggers `users_auth_change_delete` `:256-271`, `users_auth_change_deleted` `:277-293`). A loss of `superuser` (trigger `users_auth_change_superuser` `:246-253`) ends no token row (the `admin` scope stops at the next `api_token_actor`). A password reset ends sessions only (`account.rs:707` calls `Auth::end_all_in`, `ops.rs:433-447`); a master-key rotation keeps "Sessions, access tokens" and deletes each app password (`key_rotate_master`, doc `ops.rs:1879-1881`, function `:1889-…`, its `system_write_as` transaction `:1913-1931`).
- Each session end goes through `ended_in`/`end_one_in` (`sessions.rs:514-575`).
- `_auth_events`: `EVENTS` is an allowlist (`events.rs:10-62`; `record` refuses another name `:99-102`); a CLI actor is stored as `cli` with `uid` in the detail (`:110-113`); `record_in` `:144-146`; `note`/`note_from` (`ops.rs:360-381`).
- Readers: `MANAGER_EVENTS` (`events_read.rs:23-61`), `EventReader::{Superuser, Manager(ManagerReader{id, role})}` (`:66-92`) and `EventReader::of` (`:107-117`), `manager_for_tests` (`:120-124`), `SUPERUSER_READ` (`:210-214`), `MANAGER_READ` (`:223-236`, bound values `?1`..`?9`), `projected` (`:239-243`), `Auth::event_reader_of_user` (`:261-284`, the reader of `ctx.auth.events`, `crates/ferrobase/src/auth_events_service.rs:43`), `read_events` (`:293-358`). Since the first draft (commits `96e85d274`, `aa03bd488`) the manager view counts no role of the subject: each user who is not a superuser is in it (owner decision 2026-12-23, the comment of `MANAGER_READ`); the reader, the statements and their parameters keep their form.
- Bounded failure events: `Auth::failure_bound()` (`sessions.rs:1297-1302`) makes `FailureBound {limit: auth.throttle.accountFailures, window_ms}` (`pub(crate)`, private fields, `:1333-1336`); its `record_in` (`:1352-1400`) has the kinds `sign_in.failed`/`sign_in.failed_suppressed` in its static SQL: past the bound, one row counts each further failure in `detail.count`.
- Private tables: `PRIVATE_TABLES` (`schema.rs:23-46`); the delete triggers must clean each private table with a `user` column, which `tests/schema.rs:477-560` (`GOING` `:477`, `USER_ROWS_DELETED` `:487`, `USER_TABLES` `:506-523`, the test `:539`) checks. Raw SQL of server code refuses each `_` table (`ferrobase-data/src/raw_sql.rs:403`).
- Trim: hourly `Auth::trim` (`trim.rs:146-235`); `_auth_events` by age only (`auth.eventKeepDays`, `:225`); expired API tokens after 30 days (`:219-224`); `TrimReport` `:34-52` (built with `..TrimReport::default()`).
- Settings: `SettingKind` (`settings.rs:26-62`), `AuthSettings` (`:102-…`), `AuthSettings::KEYS` (`:242-291`, doc "The 46 start-time keys"), `key_specs` (`:342-349`, `from_package_json` → `Place::Start`), `from_raw` (`:369-…`), `parse` (`:738-…`), `RoleList` parse against `auth.roles` (`:772-…`), `http.csp` is JSON in a text or a `package.json` object (`parse_csp` `:875-…`); `check_package_shape` (`:626-650`); `is_secret` names a secret by the last part only (`SECRET_NAMES = ["secretKey", "clientSecret"]`, `:93`, `:548-550`); `role_rank` `:320-322`; `is_manager` (`manage.rs:120-122`). `OrgSettings::require_mfa(db)` `settings.rs:931-943`.
- Tests: `TestAuth` (`test_support.rs:303-…`, `restart` `:659`, `auth()` `:686`, `make_user` `:803`, `make_superuser` `:812`, `sign_in` `:865`, `api_token` `:878`, `impersonation_session` `:892`, `clock()` `:954`, `database()` `:960`, `enrol_totp` `:970`); the `Caller` of a session as `tests/revoke.rs:225-227`, of a token as `tests/app_passwords.rs:326-331`; settings helpers `layers(flags, process env, .env file, package_json)`, `load`, `refused` (`tests/settings.rs:25-45`; no helper for the configuration file).

Config crate:
- `Place::{Start, Deployment, Secret}` and `Level` (`ferrobase-config/src/registry.rs:6-26`); `Place::Deployment` is never read from `package.json` (`layers.rs:334-336`, refused `:466-487`). The sources (`layers.rs:36-49`): `Flag`, `Supervisor` (an org of a shard), `Env(_, Process|Supervisor|File)`, `File`, `Package`, `Default`; `describe` gives a text only (`:54-65`). An env name that starts with the env prefix of a section and names no key stops the start (`registry.rs:269-272`, `layers.rs:414-421`): a new section `api` makes each `FERROBASE_API_*` name that is not a key a start error. `AppKey` (`app_keys.rs:12-37`; `ALL: [AppKey; 11]` `:45-57`) is the one list of top keys of `"ferrobase"`; `crates/ferrobase/tests/serve_settings.rs:108-121` requires each `Place::Start` section to be an `AppKey`; `crates/ferrobase/tests/fixtures/keys.txt` lists every key, one line `key Place Level repeat flag dev` (`s3_the_keys_are_the_ones_of_the_fixture`, `serve_settings.rs:96-105`). Other readers of `keys.txt`: `crates/ferrobase/tests/shard_settings.rs:34`, `crates/ferrobase/tests/convert_settings.rs:129`, and the router (`crates/ferrobase-router/src/keys.rs:8`, `include_str!` at compile time; a hosting plan may set each `Org` key that is not a secret and not in `REFUSED_KEYS`/`REFUSED_FAMILIES`, `keys.rs:91-120`).

Control ops and reads:
- `ServerOps` names and dispatch (`crates/ferrobase/src/server_ops.rs:453-498`); `package.list` (`:378-387`, `rows_json` `package_command.rs:98-120`), `package.grants` (`:391-400`, `grants_command::show` `grants_command.rs:68-…`). `backup.list` lists the target only (`backup_service.rs:252-259` → `list_locked` `:347-376`); the pre-migration list exists only in the CLI (`backup_command.rs:343-350` opens `<data>/backups/pre-migration` with `LocalTarget::open_read_only`, `list`/`list_direct` `:413-466`). `package.ops` gives the newest `OPS_LIST_LIMIT = 50` rows, no page (`operation/live.rs:1646-1672`, `operation/steps.rs:50`).
- `_package_ops` DDL and reads (`ferrobase-data/src/package_ops.rs:13-19`; `op_on` `:214-223`, `ops_on` `:227-233` orders by `rowid DESC`; `Database::op_begin` `:265-271`, `Database::ops` `:324-338`); DDLs run at each open (`database.rs:4464-4475`, `PACKAGE_OPS_DDL` `:4470`); start marking of package ops `mark_crashed` (`operation/steps.rs:1395-1415`, on its own connection), called from `base_set::at_start` (`operation/base_set.rs:332-342`, from `lib.rs:1554`, before the database opens).
- The binary has an hourly retention timer on the data database: `audit_trim` (`crates/ferrobase/src/audit_trim.rs:179-…`, started at `instance.rs:472`; `ferrobase dev` starts none); a `read_only` refusal is no fault there.
- `Pool::current_bundle()` clones the whole bundle (`ferrobase-js/src/pool.rs:1047-1049`); `Bundle::build` is `bundle.rs:54`. `Pool::current_build` does not exist yet (Task 8).
- The first word of each core table must be a reserved package name (`crates/ferrobase/tests/reserved_names.rs:66-113` `NAMED_CORE_TABLES`, tests `:117-…`, `RESERVED_PACKAGE_NAMES` `ferrobase-data/src/names.rs:127-182`); `operator` is not reserved yet.
- The start of an instance: `lib.rs::start` (`:1473-…`) holds the `registry` (`:1495`) and the `layers` (`:1500-1503`, `package_layers` `:1505`) and gives `Started` (`:1284-…`), which `Instance::open_in` takes apart (`instance.rs:289-319`). `Instance` keeps no layers or registry now.

Client:
- `auth.fetch(input, init)` sends the session bearer to the server's own origin and renews once (`client/src/auth/index.ts:226-233,719-…`). Helper pattern: `client/src/auth/admin.ts` (`fieldOf` `:34`); `FerrobaseError(code, message, limit?, {field, reason, seq, detail})` (`client/src/protocol.ts:432-…`). Exports `client/package.json:9-37`. Client tests run against `target/release/ferrobase-test` (`client/tests/auth-server.ts:18`, `startAuthServer` `:199-…`), whose clock a test moves; `server.cli` runs `target/release/ferrobase` (`BINARY`, `:16`), so both binaries must be built. The client has no biome and no lint script: its checks are `vitest` and `tsc --noEmit` (`typecheck`).

README: "Auth" `README.md:56-122` (the auth event log bullet `:94`), "The scopes of an API token" `:123-160` (table `:127-158`), "Configuration" `:270-…` (the sources list `:274-282`), "Remote exit codes and JSON" `:1486-…`, "The v1 API" `:1535-1586`. `crates/ferrobase/tests/readme.rs` runs the commands of the Auth block (`<!-- test: auth-commands -->`) and reads the JSON conditions of the README.

## Rulings (what — why — cost if wrong)

1. **Modules.** Auth crate: `src/operator.rs` (groups, permissions, `TokenStepUp`, event kinds and writer, readers' kinds) and `src/operator_grants.rs` (the table work and the step-up check). Data crate: `src/operator_runs.rs`. Binary: `src/operator_http/{mod,access,grants,runs,reads,settings_read}.rs` and `test_routes.rs` (feature `test-support`). — the auth crate owns credentials and events; runs live beside `_package_ops` — a move later is a rename.
2. **Routes** (each below `/api/ferrobase/v1/operator/`; fixed log name in brackets; group need after the colon): `GET me` [`me`]; `GET packages` [`packages.list`]: `packages`; `GET packages/ops` [`packages.ops`]: `packages`; `GET packages/{name}/grants` [`packages.grants`]: `grants` or `packages`; `GET backups` [`backups.list`]: `backups`; `GET settings` [`settings.read`]: any `settings:`/`secrets:` group; `GET mfa` [`mfa.read`]: `mfa`; `POST grants` [`grants.create`]; `GET grants` [`grants.list`]; `DELETE grants/{id}` [`grants.revoke`]; `GET runs` [`runs.list`]; `GET runs/{id}` [`runs.get`]; other path [`unknown`], other method [`method`]. With `test-support` only: `POST _test/change` [`test.change`], `POST _test/runs` and `POST _test/runs/{id}` [`test.runs`]. `operator/{*rest}` is its own catch-all, so an unknown operator path logs under `ferrobase::operator_api`. — spec — none.
3. **Order of the checks** of an operator request: `admit_request`; the bearer with no scope need (`caller_of(.., None, ..)`); `limits.admit` (the v1 credential limit, shared); then, before any body byte: a token without `admin` → 403 `insufficient_scope` ("the token has no scope admin"), a read route also needs `read` (README rule "each answer that gives data needs `read`"); an impersonation session → 403 `not_allowed`; the actor (token: `api_token_actor`, not a superuser now → 403 `forbidden` "the scope admin works only while the user is a superuser"; none → 401 `invalid_token`; session: `actor_of`, none → 401 `session_ended`); the group need → 403 `forbidden`. `POST grants` names its group in the body: before the body it needs "holds at least one group", after the body "holds the named group". `DELETE grants/{id}` and `GET grants`/`me`/`runs` need no group. — spec, and the R48 scope rule — a token with `admin` but no `read` cannot read: documented.
4. **Groups.** `OperatorGroup::{Packages, Grants, Backups, Restore, Settings(Section), Secrets(Section), Mfa}`, `Section::{All, Named(String)}`; `Named` is one of `backup`, `upgrades`, `packages`, `auth`, `mail`, `api`, or `pkg.<n>` with `n` of the package-name form (`ferrobase_data::names` rules; not checked against the installed set, so a typo grants nothing). `settings:*` holds each `settings:<s>`; `secrets:*` each `secrets:<s>`; no other group holds another. A superuser holds `GroupSet::all()` (the seven names of the spec example). Any other actor (CLI, system, package) holds nothing here (the control socket keeps its own rule). — spec — none.
5. **`operator.permissions`** is a new `AuthSettings` key, `SettingKind::OperatorPermissions`, default `{}`, `Place::Start`, `Level::Org`: a JSON object in a text (flag, env, `.env`, file) or a `package.json` object (as `http.csp`), each member a role of `auth.roles` → a list of group names, each once. Refusals are `invalid_config` with `the setting operator.permissions (<source>): <what>`, where `<what>` names neither the role nor the group ("names a role that is not in auth.roles", "names a group that is not known", "names a group two times", "must be an object of roles to lists of groups"). No stored source exists (PR 3 must not add one). — spec — none.
6. **`api.tokenStepUp`** is a new `AuthSettings` key, `SettingKind::TokenStepUp` (`required` | `off`, default `required`), `Place::Start`, `Level::Org`. `AppKey` gets `Operator` (`operator`, only the member `permissions`) and `Api` (`api`, only the member `tokenStepUp`); `check_package_shape` refuses another member. The two new sections make `FERROBASE_OPERATOR_*` and `FERROBASE_API_*` env prefixes of a section (fact above: such a name that is not a key stops the start). — spec (`package.json` is a listed source, so not `Place::Deployment`) — owner answer O7: yes, with a start warning for `off` from `package.json`.
7. **Grant text and row.** Text `fb_grant_<id>_<secret>`: fixed prefix, `id` 12 chars `[a-z0-9]` (`api_tokens::new_id`, made `pub(crate)`), secret 32 random bytes base64url (43). Only `random::sha256(text)` is stored. Table (auth `PRIVATE_TABLES`, `STRICT`): `_operator_grants (id TEXT PK, user TEXT NOT NULL, hash BLOB NOT NULL, group_name TEXT NOT NULL, function TEXT, single_use INTEGER NOT NULL CHECK IN (0,1), session TEXT NOT NULL, created_at, expires_at INTEGER NOT NULL, used_at INTEGER, revoked_at INTEGER, ended_at INTEGER, ended_reason TEXT)`, index on `user`. — as API tokens (spec) — the prefix is public format (owner item O5).
8. **Grant creation** (`POST grants {group, fn?, singleUse?, minutes?}`, `deny_unknown_fields`): a session of kind `user` only (a token: 403 `not_allowed`); `require_step_up` passes; the caller holds `group`; `fn` matches `[a-z][a-z0-9_]{0,63}` (not checked against a list); `minutes` 1..=`auth.stepUpMinutes`, default `auth.stepUpMinutes`; at most `MAX_LIVE_GRANTS = 50` live grants of the user (counted in the write; else 422 `too_many_grants`). `expiresAt = min(now + minutes, proof.validUntil, session.expires_at)`: a grant never outlives the proof or the session that made it (a later refresh of the session does not extend the grant). Answer `201 {grant, id, expiresAt}`. — spec — owner item O1.
9. **A grant is live** while: not revoked, not ended, not expired (`expires_at > now`), not used when single-use, and its `session` row is live (`ended_at IS NULL AND expires_at > now`). A delete removes the rows (triggers). Every other end writes `ended_at` (the Auth timer time) and `ended_reason` in its own write, once (`ended_at IS NULL` in each UPDATE). Each session end (sign-out, sign-out-all, password reset and change, MFA reset, a disable, the re-enable path, the trim) goes through `end_one_in`, which ends the session's grants. `reset-secrets` and the master-key rotation (`key_rotated`) call `end_grants_in`. The grant's `expires_at` is clamped to the session's `expires_at` (ruling 8). So "ended" is one rule, `ended_at IS NOT NULL`, plus the time rule `expires_at > now`. The session join is only a second guard against a missed write (coordinator ruling, Task 2 fix rounds). — the spec's five end paths, with one hook in place of five — owner items O2, O6.
10. **The step-up check of a change**: `Auth::operator_step_up(caller, actor, OperatorCall {group, function, need}, grant_header, source) -> Result<StepUpProof, OperatorRefusal>`:
    - kind `impersonation` → `not_allowed` (403);
    - kind `user` → `require_step_up` → `StepUpProof::Session` (a grant header on a session is ignored: the session proof rules);
    - kind `api_token`, `need = SessionOnly` → `reauth_required`, reason `session_only` (PR 3 uses it for `api.tokenStepUp` itself);
    - token, header present → verify and use it (below), also when `api.tokenStepUp = off` (a bad grant is never ignored);
    - token, no header, `off` → `StepUpProof::NotRequired`; `required` → `reauth_required`, reason `grant_missing`.
    Verify and use, in one `system_write`: the row by id from the text (no row or a hash that differs → `grant_unknown`); `user ≠ caller.user` → `grant_other_user`; the grant's group does not hold the call's group, or `function` set and ≠ the call's → `grant_other_scope`; revoked → `grant_revoked`; ended or its session not live → `grant_ended`; expired → `grant_expired`; single-use and used → `grant_used`; then a single-use grant is `UPDATE … SET used_at = ?now WHERE id = ? AND used_at IS NULL` and a change count of 0 is `grant_used`; the event `operator.grant.used` (outcome `ok`) is in the same transaction. Each refusal is 403 `reauth_required` with `reason` = the code. The grant is used before the change runs; a change that then fails does not give the use back. — spec; one writer transaction makes "exactly one wins" — a failed change needs a new single-use grant.
11. **Event kinds** added to `EVENTS`: `operator.grant.created`, `operator.grant.used`, `operator.grant.revoked`. Each later PR adds the kinds of its functions with the function (the list is an allowlist; a kind with no writer is dead text). The writer `record_operator_in(tx, kind, OperatorEvent)` puts `group`, `fn`, `outcome` (`ok`, `forbidden`, `reauth_required`), and the extra keys (`grantId`, `singleUse`, `expiresAt`, `reason`, later `runId`) in the detail; never a grant text, a value of a secret or a body. Kind = `operator.<family>.<fn>` with the family of the group (`settings`, not `settings:api`), as the spec's `operator.settings.api_token_step_up`. The actor is the writer's own form (a CLI actor is `cli` with `uid`). — spec; `events.rs:116-119` — none.
12. **Refused attempts as events.** A refused change attempt (`forbidden`) and a refused use of a presented grant (`reauth_required` with a header) write an event; a read, a refused read, and a change with no header refused for `grant_missing` write the log line only. The refusal rows of one user are bounded as failed sign-ins: at most `auth.throttle.accountFailures` rows with `outcome ≠ ok` of kind `operator.%` in `auth.throttle.windowMinutes`; past it, the newest such row of the window gets `detail.count + 1`. The bound is `Auth::failure_bound()`; `record_operator_refusal_in` has its own static count and update statements (the ones of `FailureBound::record_in` name the sign-in kinds), and reads `limit`/`window_ms` through `pub(crate)` fields or accessors. — spec ("event volume of `forbidden`"), `sessions.rs:1297-1302,1352-1400` — owner item O4.
13. **Readers of operator events.** `ManagerReader` gets `groups: GroupSet` and `manager: bool`; `EventReader::of` and `event_reader_of_user` give a `Manager` reader to a role that is a manager role or holds a group (else `forbidden`, as now). The manager statement (`MANAGER_READ`, now `?1`..`?9`) gets one more term: `OR (e.event LIKE 'operator.%' AND (detail ->> '$.group' IN json_each(?10) OR a prefix of json_each(?11) starts it))`, `?10` the exact groups, `?11` the prefixes (`settings:` for `settings:*`, `secrets:` for `secrets:*`), and the terms of the manager view only when `?12 = 1` (the reader is a manager); the numbers have no gap, as rusqlite binds by count. The shared filters (`?1`..`?6`) and the reader's own users-row recheck (`?8`, `?9`) apply to both terms. An operator row is visible whoever the actor is (a superuser too); its detail is projected through `OPERATOR_EVENTS` (`group`, `fn`, `outcome`, `reason`, `grantId`, `singleUse`, `expiresAt`, `runId`, `count`); its request fields are blank unless the reader is the actor. One static statement with bound values. — spec S8 — owner item O3.
14. **Runs table** (`ferrobase-data`, DDL at open beside `_package_ops`): `_operator_runs (seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, group_name, function, actor, credential CHECK IN ('session','token','cli','system'), state CHECK IN (six states), step, rev INTEGER NOT NULL, progress, result, error, package_op, backup_set, created_at, updated_at, ended_at) STRICT`, index `(group_name, seq)`, and partial indexes `(created_at)` and `(seq)` `WHERE ended_at IS NOT NULL` for the trim. `seq` is the start order: ids do not keep it, and SQLite cannot index `rowid` (Task 5 review). `step` and `error` ≤ 128 bytes. `progress` ≤ 16 KiB and `result` ≤ 64 KiB of JSON text (`run_too_large` else); an end state sets `ended_at`; a change of an ended run is `run_ended`. `operator` joins `RESERVED_PACKAGE_NAMES` (`_operator_runs`, `_operator_grants`). — spec — owner item O8.
15. **Start marking**: `interrupt_runs_on(conn, now)` makes each `queued`/`running` row an end state: with `package_op` whose row has an end state, that state (`done_with_errors` after a commit, as `interrupt_ops_on` left it); else `interrupted` (`error = "interrupted"`). It runs in `Instance::open_in` after `crate::start` gives the open database (`instance.rs:289-319`, so after `base_set::at_start` marked the package ops, `lib.rs:1554`) and before the router serves. `dev` runs no marking (it has no long work). — spec — none.
16. **Retention of runs**: the same marking call and each `run_begin` delete ended rows older than 90 days (`created_at`) and ended rows past the newest 10,000 (`ORDER BY id DESC`); an active row is never deleted. No new timer. (Fact correction: the binary already has an hourly timer on the data database, `audit_trim`, started in `Instance::open_in`; the runs could trim in it. This plan keeps the trim at the marking and at `run_begin`; see the report.) — spec numbers; `_auth_events` trims by age in a timer (`trim.rs:225`), `audit` by age and count in `audit_trim` — old rows of a server that makes no run stay until its next start (at most 10,000 rows).
17. **The notifier** `RunBoard` (binary): one value of the instance, `watch::Sender<u64>` bumped after each committed run write, and a gauge of waiting polls. The only writer API is `RunBoard::begin(NewRun)` / `RunBoard::change(id, RunChange)` (later PRs and the test routes call it). Both are `pub`: in PR 2 only the `test-support` routes call them, so a `pub(crate)` fn is dead code in the product build (`cargo clippy --workspace --lib --bins -- -D warnings`). A long-poll subscribes before it reads the row, so a write between the read and the wait is not lost. The wait bound `POLL_WAIT = 25 s` is a field (`OperatorService::with_poll_wait`) and the wait runs on the API clock (`before(clock, …)`), so a test moves a `TestClock`. At most `MAX_WAITING_POLLS = 256` waits in the server; a poll beyond it answers 503 `server_busy` (`Retry-After: 1`). The poll holds its credential's in-flight place for the wait. — spec — none.
18. **Run visibility**: a superuser reads each run; another user reads a run when it is the actor, or holds the run's group; else 404 `not_found` (no hint that the id exists). `GET runs?group&before&limit`: `limit` 1..=100 (default 50), `before` a run id, newest first by id, `{runs, next}`. — spec — none.
19. **Reads.** `GET packages` = the extra op `package.list` (live states) and, per row, the `grants` object of `package.grants` (`asked`, `granted`), plus `build` (the live pool's `BuildIdentity`) and `server: {version}`; the live pool gives `Pool::current_build()` (new, a clone of the small field). `GET packages/ops?before&limit` reads `_package_ops` directly (new `ops_page_on`: `before` an op id, `limit` 1..=100, default 50, newest first in the order of `ops_on` (`rowid DESC`; `before` is `rowid < (SELECT rowid FROM _package_ops WHERE id = ?)`), `{ops, next}`). `GET packages/{name}/grants` = op `package.grants`. `GET backups?from=target` (default) = op `backup.list`; `from=pre-migration` = new `backup_service::list_pre_migration(data)` over `<data>/backups/pre-migration`, read-only, the same set JSON. `GET mfa` = `OrgSettings::require_mfa`. An op that the server lacks (`unknown_op`) is 503 `unavailable_here`. — "as the control op" where one exists; the two gaps above are new reads — none.
20. **`GET settings`**: `{keys: [...]}`, each key of the start's registry whose section the caller holds: a non-secret key needs `settings:<s>` (or `*`); a secret key needs `secrets:<s>` (or `*`), else it is left out. Sections: rule 4; keys of no section (`http.*`, `tls.*`, `serverCode.*`, `storage.*`, `files.*`, `log.*`, …) are never listed. Each entry `{key, value, secret, set, source, writable: false, appliesAt}`: `value` is the value of the start (layers of the start, else the default, as `config show`), `null` for a secret; `set` is "a source other than the default" (secret: a source exists); `source` is one of `flag`, `supervisor`, `env`, `dotenv`, `file`, `packageJson`, `database`, `default`; `appliesAt` is `restart` for a non-secret key and for a secret with `restart_needed`, else `now`. The non-secret values come from the layers and the registry of the start (`ConfigSnapshot`): `lib.rs::start` has them (`registry` `:1495`, `package_layers` `:1505`; `Instance` keeps none now), puts a snapshot in `Started`, and `Instance::open_in` gives it to `with_config`; the code of `config show` (which turns each `ferrobase_config::Source` into a text at once) keeps the `Source` value; `crates/ferrobase/src/config_view.rs` holds the shared view, and the entry code stays in `config_command.rs` (Task 9 review: accepted, no move needed). `source` maps `Flag` → `flag`, `Supervisor` and `Env(_, Supervisor)` → `supervisor`, `Env(_, Process)` → `env`, `Env(_, File)` → `dotenv`, `File` → `file`, `Package` → `packageJson`, `Default` → `default`; a secret's `SecretSource::{Env, EnvFile, Database}` → `env`/`dotenv`/`database`. Secrets from `auth.secrets().list(&auth)` (`crates/ferrobase-auth/src/config_secrets.rs:330-…`). — spec; README "A value changes at a restart. A secret changes at once." — none.
21. **`GET me`**: `{user: {id, role, superuser}, groups: [names], stepUp: {validUntil: <ms>|null}, grant: {id, group, fn, expiresAt} | null}`. `validUntil`: a session that passes `require_step_up` → `proved_at + stepUpMinutes`; else `null` (a token: `null`). With a grant header from a token, `grant` is its scope after the checks of ruling 10 with no use (a refused grant → 403 `reauth_required` with the reason; a script tests its grant). — spec — none.
22. **The step-up check over HTTP before PR 3**: the auth-crate tests call `operator_step_up` directly for each case of the spec; the binary adds one test-support route `POST _test/change {group, fn?, sessionOnly?}` that runs the full route checks and `operator_step_up`, and answers `{proof: "session"|"grant"|"notRequired"}`; it writes no change event (its kind is not in `EVENTS`). A product build has no such route. — the grant routes are the only real changes, and a token cannot make a grant — PR 3 must route its writes through the same `operator_step_up` call (Review Focus 1 of PR 3).
23. **Log line**: target `ferrobase::operator_api`, event `operator_api`: `request_id`, `user`, `credential`, `route` (ruling 2), `group` (the group that the route checked, the body's group for `grants.create`, `""` else), `status`, `code`, `ms`. Never a body, a header value, a grant, a key value. — spec — none.
24. **Client** `@ferrobase/client/operator` (`client/src/operator.ts`, export `"./operator"`): `createOperator({ fetch, grant? }) -> Operator` where `fetch` is `auth.fetch` or any bearer `fetch`; `grant` puts `X-Ferrobase-Step-Up` on each request. Functions: `me`, `packages`, `packageOps`, `packageGrants`, `backups`, `settings`, `mfa`, `createGrant`, `grants`, `revokeGrant`, `run`, `runs`, `withGrant(grant)`. An error answer throws `FerrobaseError(code, message, undefined, {reason})`. — spec — none.

### Owner items (decisions only the owner can make)

- **O1 (ruling 8)** A grant ends at `min(now + minutes, the end of the step-up proof that made it)`. A screen that steps up at minute 0 and asks for a 10-minute grant at minute 8 gets a 2-minute grant. Alternative: `now + minutes` (a grant can then outlive its proof by up to `auth.stepUpMinutes`).
- **O2 (ruling 9)** A grant also ends when the session that made it ends (a sign-out of that browser ends the grant that a CI job holds). The spec names five end paths; this rule covers them and adds the sign-out of the one session.
- **O3 (ruling 13)** A role reads each operator event of its groups, also the rows of a superuser actor (the manager view hides the rows of a superuser). Without it, a `backups` role does not see who restored.
- **O4 (ruling 12)** Refused change attempts and refused grant uses are bounded events per user (`auth.throttle.accountFailures` rows per `auth.throttle.windowMinutes`, then one counting row). A refused read writes no event.
- **O5 (ruling 7)** The grant text prefix `fb_grant` is fixed (not `auth.apiTokenPrefix`). Secret scanners and scripts will depend on it.
- **O6 (ruling 9)** A master-key rotation ends every grant (spec). API tokens survive a rotation and a password reset (fact F1); grants do not.
- **O7 (ruling 6) — owner answer 2026-12-23: YES.** `api.tokenStepUp` (also `off`) can come from the app's `package.json`. GET settings shows its source. An `off` value from `package.json` writes one `warn` line at the start (event `api_token_step_up_off`, the key and its source, no secret). Only an `admin`-scope token of a user who is a superuser now may use a grant (owner, confirmed). The task that adds the key (Task 1) adds the start warning and its test.
- **O8 (ruling 14)** `operator` becomes a reserved package name (the first word of the two new core tables). A package named `operator` then fails to install.

## Global Constraints

- TDD: each task starts with a test that fails on an assertion (add the new signatures with stub bodies that return a wrong value, never `todo!()`, and see the assertion fail); then the code; then the test passes.
- No sleeps or time bounds in tests except `HANG_GUARD` (a failure path only). The long-poll test never waits 25 s: it moves the `TestClock` of the API (`with_poll_wait` and the clock are injected) and waits on the waiting gauge of `RunBoard`. No fixed ports (`--port 0`). No real network. Tempdirs 0700 (`ferrobase_testlog::private_tempdir()`). No `unwrap`/`expect`/`unreachable` on production paths. Never build SQL text from a variable: every statement of this plan is a static text with bound values (lists go through `json_each(?n)`). No new process-wide state (`RunBoard` and the services are fields of the instance; tests never call `std::env::set_var`). Start tasks and threads only with the `ferrobase_spawn` helpers (`ferrobase_log::spawn`, `ferrobase_log::spawn_blocking`, `ferrobase_spawn::spawn_thread`; `clippy.toml` bans `std::thread::spawn` and `tokio::spawn`, tests included). No `unsafe`.
- Tests that list keys, groups, routes, files or events compare sets, not counts.
- Each commit compiles; stage named paths only (`git add <paths>`); never `git add -A`. No mention of AI in commits.
- Build and test only on the Linux machine: `/Users/nas/code/vendor/bin/buri-run /Users/nas/code/ferrobase-g16-2 -- env CARGO_BUILD_JOBS=16 <cmd>`. Below, `$BR` stands for exactly that prefix. Each crate has one test binary `integration` (`cargo test -p <crate> --test integration -- <module>::<test>`; a new test file is a `mod` of the crate's `tests/main.rs`, name order). Per task: the task's own tests, `$BR cargo fmt --all --check`, one `$BR cargo clippy -p <changed crates> --all-targets -- -D warnings`, and the product feature set `$BR cargo clippy --workspace --lib --bins -- -D warnings` (the second clippy step of CI: an item that only `test-support` code reads is dead code there).
- A task that changes a shared type (`AuthSettings`, `AppKey`, `EventReader`, `ApiBackend`, `DataApi`, `Pool`, `RESERVED_PACKAGE_NAMES`, `keys.txt`) also runs `$BR cargo clippy --workspace --all-targets -- -D warnings`.
- Rustdoc must pass as the `Rustdoc` step of the `rust-lint` job of `.github/workflows/ci.yml` runs it, with `RUSTDOCFLAGS=-D warnings`: `$BR env RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps --document-private-items`, and the same with `--features` of each `<crate>/test-support` of that step. Each task runs both. In docs, name a private item (or an item behind `cfg(feature = "test-support")`, from a doc that is not behind it) in plain backticks, never as an intra-doc link `[`…`]`.
- A task runs the tests of every module that loads or builds what it changes, named in its Step 4 (lessons: a change to the JS server module broke `ferrobase-js` `quickjs_facts`; a change to build ids broke `ferrobase` `operation_ota`). `keys.txt` is read by `serve_settings`, `shard_settings`, `convert_settings` and the router (`ferrobase-router`, at compile time); the README by `readme`; `ApiBackend`/`DataApi` by the v1 tests (`files_v1`, `remote_*`) and `dev` (`dev_session`, `dev_backend`); the build identity by `build_identity` and `operation_ota`.
- Client JS: `$BR sh -c 'cd client && pnpm install --frozen-lockfile && pnpm exec <tool> …'`; never `npx`. The client tests need both release binaries: `cargo build --release -p ferrobase` and `cargo build --release -p ferrobase --features test-support --bin ferrobase-test` (as the release job of CI).
- Docs in ASD-STE100 style like the README (short sentences, simple tenses, one word one meaning). The README changes in the task that changes the behaviour. A new README section "Operator functions for an app" (after "The v1 API"), and an "API settings" note for `api.tokenStepUp` in "Configuration".

## Review Focus

1. Two requests with one single-use grant at the same time — exactly one passes, the other is `grant_used`, one `operator.grant.used` row with outcome `ok` (Task 3, `a_single_use_grant_passes_one_of_two_concurrent_uses`).
2. A superuser makes a grant, then loses `superuser`; the token with the grant calls a change — `forbidden` before the grant is read, and the grant stays unused (Task 6, `a_demoted_token_user_is_forbidden_before_the_grant_is_read`).
3. A run changes between the read of the row and the start of the wait — the poll answers the new row at once (Task 7, `a_change_between_the_read_and_the_wait_is_not_lost`).
4. A role with only `settings:backup` — `GET settings` lists only non-secret `backup.*` keys, no secret, no `http.*`, no `api.*` (Task 9, `a_section_group_sees_only_its_section`).
5. A restart with a run `running` linked to a committed package op, and a live grant — the run is `done_with_errors`, the grant still verifies after the restart (Tasks 2 and 5: `a_grant_survives_a_restart`, `a_run_of_a_committed_op_copies_its_mark`).

## Security checklist (every implementer brief carries it; every review checks it)

- **Threads and races.** A single-use grant is used in one writer transaction with `WHERE used_at IS NULL` and a change count check (ruling 10); the live-grant count is read in the write that inserts (ruling 8). `RunBoard` bumps its `watch` only after the commit; a poll subscribes before it reads (ruling 17); a `watch` never queues, so a burst of writes gives one wakeup and one read of the row (the truth). The waiting gauge goes down in a `Drop` guard (also on a dropped connection). No lock is held across an `.await`. A use of a grant, its revoke and the end of its session are each one writer transaction, so they are in one order. The actor read (`api_token_actor`/`actor_of`) and the use of the grant are two steps: a demotion between them lets that one request pass with the rights of the read, as each `admin()` route does today; the reviewer checks that no other step reads the rights again from a cache.
- **Scope and authority.** Every operator route runs ruling 3 before it reads a body byte; the group set is computed again for each request from the users row (`actor_of`/`api_token_actor`), never cached; `operator.permissions` has no stored source. A token needs `admin`, and `admin` works only while the user is a superuser. An impersonation session is `not_allowed` on every route, the grant routes and `me` included. A grant is bound to its user and its group (and fn); a token never makes a grant. A run or a grant of another user is `not_found`/`grant_other_user`, never its content. The settings read never shows a secret value, and lists no key of a section the caller does not hold. Server code cannot read `_operator_grants` (auth `PRIVATE_TABLES`, the guard) or `_operator_runs` (raw SQL refuses each `_` table). The two new keys have the sources of the layers: also `Supervisor` for an org of a shard, and a hosting plan of the router may set them (both are `Org` keys that are not secrets; `ferrobase-router/src/keys.rs:91-120`).
- **Limits on size, time and count.** Body ≤ 1 MiB (v1 cap); `minutes` ≤ `auth.stepUpMinutes`; ≤ 50 live grants per user; pages ≤ 100; `fn` ≤ 64 bytes; `progress` ≤ 16 KiB, `result` ≤ 64 KiB; a poll waits ≤ 25 s and holds one of its credential's 16 places; ≤ 256 waiting polls in the server; refusal events bounded per user per window (ruling 12); runs ≤ 10,000 ended rows and 90 days (ruling 16); `before` and a run id ≤ 64 bytes, `group` of `GET runs` parsed as a group (else `invalid_request`), `since` a `u64`; a grant header of another form, or longer than the form, is `grant_unknown` with no read of the table; two `X-Ferrobase-Step-Up` headers are `invalid_request`; the user agent of an event is cut to 256 characters (`source_of`).
- **Durability across restarts.** Grants are rows (hash only) and verify after a restart; runs are rows and are marked at the start (ruling 15); `RunBoard` starts empty and a poll after a restart reads the row. The credential limit and the waiting gauge are in memory and start empty.
- **Descriptors and temp files.** No new file or temp file: the pre-migration list opens the target read-only through `LocalTarget::open_read_only` as the CLI does (`backup_command.rs:343-350`), and closes it at the end of the request; tests use `private_tempdir()`. A long-poll keeps its connection (one socket descriptor) for at most 25 s; the cap of 256 waiting polls bounds those descriptors.
- **Fail-closed defaults.** `api.tokenStepUp` defaults to `required`; `operator.permissions` defaults to `{}`; an unknown group or role stops the start; a storage error while the groups, the grant or the step-up proof are read is a refusal (`storage`, 500), never a pass; a grant header that does not parse is `grant_unknown`; a session with a stale proof is `reauth_required`; a missing service is 503, never an empty "allowed" answer. A `read_only` app (plan 9-1) refuses the writer: a grant create or use is then a refusal (`read_only`, 503), never a pass; the start marking of the runs goes through the writer (not a connection of its own as `mark_crashed`), so a `read_only` refusal of `interrupt_runs` at the start is one `warn` line and the start goes on (Task 7; the rows stay `queued`/`running` until the next start, and a poll reads them as they are).

---

### Task 1: The keys `operator.permissions` and `api.tokenStepUp`

**Files:**
- Create: `crates/ferrobase-auth/src/operator.rs` (the group types and the parse; Task 2 adds the event writer)
- Modify: `crates/ferrobase-auth/src/lib.rs` (`pub mod operator;`, name order), `crates/ferrobase-auth/src/settings.rs` (`SettingKind` `:26-62`, `KEYS` `:242-291` and its doc "The 46 start-time keys" (48 after), `AuthSettings` fields `:102-…`, `from_raw` `:369-…`, `parse` `:738-…`, `check_package_shape` `:626-650`)
- Modify: `crates/ferrobase-config/src/app_keys.rs` (`AppKey` `:12-37`: `Operator`, `Api`; `ALL` `:45-57` becomes `[AppKey; 13]`; `name()`; the module doc lists the keys)
- Modify: `crates/ferrobase/tests/fixtures/keys.txt` (two lines in key order, the columns of the file: `api.tokenStepUp Start Org false - dev` and `operator.permissions Start Org false - dev`)
- Test: `crates/ferrobase-auth/tests/operator_settings.rs` (new; `mod operator_settings;` in `tests/main.rs`)
- Docs: `README.md` "Configuration" (`:270-288`: the `package.json` list of item 5 `:279` gets `operator` and `api`; a new paragraph **API settings** for `api.tokenStepUp`), "Auth" (`:56-122`, outside the `auth-commands` block: one bullet for `operator.permissions`)

**Interfaces:**
- Produces (`ferrobase_auth::operator`):
  - `pub enum Section { All, Named(String) }`, `pub enum OperatorGroup { Packages, Grants, Backups, Restore, Settings(Section), Secrets(Section), Mfa }` (`Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash`); `OperatorGroup::parse(&str) -> Option<OperatorGroup>`, `name(&self) -> String`, `family(&self) -> &'static str`.
  - `pub struct GroupSet(BTreeSet<OperatorGroup>)`: `all()`, `holds(&self, &OperatorGroup) -> bool` (ruling 4), `holds_any(&self) -> bool`, `holds_family(&self, family: &str) -> bool`, `names(&self) -> Vec<String>`, `exact_and_prefixes(&self) -> (Vec<String>, Vec<String>)` (for ruling 13).
  - `pub struct OperatorPermissions(BTreeMap<String, GroupSet>)`: `of_role(&self, role: &str) -> GroupSet`.
  - `pub enum TokenStepUp { Required, Off }`.
  - `impl Auth { pub fn operator_groups(&self, actor: &Actor) -> GroupSet }` (superuser → `all()`; `Actor::User` → `of_role(role)`; else empty).
- Produces (`AuthSettings`): `pub operator_permissions: OperatorPermissions`, `pub api_token_step_up: TokenStepUp`.
- Produces (`ferrobase_config`): `AppKey::Operator` (`"operator"`), `AppKey::Api` (`"api"`).

- [ ] **Step 1: Write the failing tests** in `tests/operator_settings.rs` (helpers as `tests/settings.rs:25-45`: `layers(flags, process env, .env file, package_json)`, `load`, `refused`; that helper has no configuration file, so `from_file` here is the `.env` file and the configuration file source is covered by a `Layers { file: Some(..) }` built as `tests/settings.rs` does elsewhere, or left to `crates/ferrobase/tests/config_cli.rs`):

```rust
#[test] fn the_permissions_map_roles_to_groups_from_each_source() {
    // auth.roles = owner,member. The same map from --set, FERROBASE_OPERATOR_PERMISSIONS, the file text and package.json:
    // {"owner": ["packages", "settings:*", "secrets:backup", "settings:pkg.crm"], "member": ["backups"]}
    for layers in [from_flag, from_env, from_file, from_package] {
        let settings = load(&layers);
        let owner: BTreeSet<String> = settings.operator_permissions.of_role("owner").names().into_iter().collect();
        assert_eq!(owner, BTreeSet::from(["packages".into(), "settings:*".into(), "secrets:backup".into(), "settings:pkg.crm".into()]));
        assert!(settings.operator_permissions.of_role("member").holds(&OperatorGroup::Backups));
        assert!(settings.operator_permissions.of_role("other").names().is_empty());
    }
    assert_eq!(load(&layers(&[], &[], &[], Value::Null)).operator_permissions.of_role("member").names(), Vec::<String>::new());
}
#[test] fn a_wrong_permission_value_stops_the_start_and_names_no_value() {
    // each: invalid_config, message contains "operator.permissions" and the source text, and not the bad name
    for (value, bad) in [(r#"{"ghost": ["packages"]}"#, "ghost"), (r#"{"owner": ["packges"]}"#, "packges"),
                         (r#"{"owner": ["settings:http"]}"#, "settings:http"), (r#"{"owner": ["packages", "packages"]}"#, ""),
                         (r#"{"owner": "packages"}"#, ""), ("[1]", ""), ("not json", "")] { /* … */ }
}
#[test] fn the_groups_hold_by_family_and_section() {
    let all = parse_set(&["settings:*"]);
    assert!(all.holds(&g("settings:backup")) && all.holds(&g("settings:pkg.crm")) && !all.holds(&g("secrets:backup")));
    let one = parse_set(&["settings:backup"]);
    assert!(one.holds(&g("settings:backup")) && !one.holds(&g("settings:*")) && !one.holds(&g("settings:mail")));
    assert_eq!(GroupSet::all().names().into_iter().collect::<BTreeSet<_>>(),
               ["packages", "grants", "backups", "restore", "settings:*", "secrets:*", "mfa"].map(String::from).into());
    for bad in ["", "settings", "settings:", "settings:http", "settings:pkg.", "settings:pkg.Bad", "PACKAGES", "secrets:*x"] {
        assert_eq!(OperatorGroup::parse(bad), None, "{bad}");
    }
}
#[test] fn the_token_step_up_is_required_by_default_and_off_only_when_set() {
    assert_eq!(load(&layers(&[], &[], &[], Value::Null)).api_token_step_up, TokenStepUp::Required);
    // "off" from each of the five sources → Off; "Off", "no", "" → invalid_config naming api.tokenStepUp
}
#[tokio::test] async fn a_superuser_holds_each_group_and_a_role_its_own() {
    // TestAuth with auth.roles=owner,member and operator.permissions {"member":["backups"]}
    // operator_groups(superuser actor) == GroupSet::all(); (member actor) == {backups}; Actor::Cli and Actor::System → empty
}
```
Also in `crates/ferrobase-auth/tests/settings.rs:646-648` the positive control (`AppKey::ALL` each as `{}`) must still load, and one case `{"ferrobase": {"api": {"nope": 1}}}` and `{"operator": {"nope": 1}}` are refused (add to `a_mistake_in_the_configuration_is_invalid_config`, `:653-671`). Add one test `the_start_warns_when_package_json_turns_the_token_step_up_off` (O7): a capture of the start with `{"api": {"tokenStepUp": "off"}}` in `package.json` has exactly one `warn` line `api_token_step_up_off` that names the key and `package.json`; with `off` from a flag, no such line.

- [ ] **Step 2: Run, see them fail.** `$BR cargo test -p ferrobase-auth --test integration -- operator_settings:: settings::` — FAIL on the assertions. The stubs must let `load` pass, or `load` panics in its helper and no assertion runs: the two `KEYS` rows, the two `AppKey` variants and the `check_package_shape` members are in place, and the parse of each new kind gives its default (`{}`, `Required`) for any value; `of_role` empty, `OperatorGroup::parse` `None`, no warn line.

- [ ] **Step 3: Implement** rulings 4–6. The parse of `OperatorPermissions` follows `parse_csp` (`settings.rs:875-…`): a `Raw::Texts` of one JSON text or a `Raw::Json` object; roles checked against `context.roles` (the parse of `auth.roles` runs first, `from_raw` order); the messages of ruling 5. Two `SettingKey` rows: `key("operator.permissions", SettingKind::OperatorPermissions, "{}")`, `key("api.tokenStepUp", SettingKind::TokenStepUp, "required")`; update the doc count. `AppKey::Operator`/`Api` with `name()`/`ALL`; `check_package_shape` accepts only `operator.permissions` and `api.tokenStepUp` members. `Auth::operator_groups` reads `self.settings`. README per Files.

- [ ] **Step 4: Run, see them pass.** Step 2 command; `$BR cargo test -p ferrobase --test integration -- serve_settings:: shard_settings:: convert_settings:: settings:: config_cli:: readme::` (`keys.txt`, AppKey sections, the README); `$BR cargo test -p ferrobase-config --test integration`; `$BR cargo test -p ferrobase-router --lib` and `$BR cargo test -p ferrobase-router --test integration -- org_files:: settings::` (the router reads `keys.txt` at compile time). PASS.

- [ ] **Step 5: Checks.** `$BR cargo fmt --all --check`; `$BR cargo clippy --workspace --all-targets -- -D warnings` (`AuthSettings`, `AppKey`, `keys.txt` are shared); `$BR cargo clippy --workspace --lib --bins -- -D warnings`; the two rustdoc runs of Global Constraints.

- [ ] **Step 6: Commit**
```bash
git add crates/ferrobase-auth/src/operator.rs crates/ferrobase-auth/src/lib.rs crates/ferrobase-auth/src/settings.rs crates/ferrobase-config/src/app_keys.rs crates/ferrobase/tests/fixtures/keys.txt crates/ferrobase-auth/tests/operator_settings.rs crates/ferrobase-auth/tests/main.rs crates/ferrobase-auth/tests/settings.rs README.md
git commit -m "auth: the operator groups, operator.permissions and api.tokenStepUp"
```

---

### Task 2: Grants: the table, create, list, revoke, ends, events

**Files:**
- Create: `crates/ferrobase-auth/src/operator_grants.rs`
- Modify: `crates/ferrobase-auth/src/operator.rs` (event writer, `OPERATOR_EVENTS`, refusal bound), `crates/ferrobase-auth/src/events.rs` (`EVENTS` `:10-62`: the three kinds), `crates/ferrobase-auth/src/schema.rs` (`PRIVATE_TABLES` `:23-46`, `TABLES`, the triggers `users_auth_change_disabled` `:236-245`, `users_auth_change_delete` `:256-271`, `users_auth_change_deleted` `:277-293`; the two delete texts stay equal), `crates/ferrobase-auth/src/ops.rs` (`key_rotate_master` transaction `:1913-1931`), `crates/ferrobase-auth/src/trim.rs` (`:219-226`, one delete; `TrimReport` `:34-52` gets `grants_deleted`), `crates/ferrobase-auth/src/api_tokens.rs:221` (`new_id` → `pub(crate)`), `crates/ferrobase-auth/src/stepup.rs` (`step_up_until`, `require_step_up` `:340-381` calls it), `crates/ferrobase-auth/src/sessions.rs` (`FailureBound` `:1333-1336` is `pub(crate)` already: its fields `limit`/`window_ms` become `pub(crate)` for `operator.rs`; `Auth::failure_bound()` `:1297-1302` makes it), `crates/ferrobase-auth/src/lib.rs`
- Modify: `crates/ferrobase-data/src/names.rs:127-182` (`"operator"`, sorted), `crates/ferrobase/tests/reserved_names.rs:66-113` (`NAMED_CORE_TABLES` gets `_operator_grants`; Task 5 adds `_operator_runs`)
- Test: `crates/ferrobase-auth/tests/operator_grants.rs` (new), `crates/ferrobase-auth/tests/schema.rs` (`USER_ROWS_DELETED` `:487`, `USER_TABLES` `:506-523`)

**Interfaces:**
- Consumes: Task 1 `OperatorGroup`, `GroupSet`, `Auth::operator_groups`.
- Produces (`ferrobase_auth::operator_grants`):
  - `pub const GRANT_PREFIX: &str = "fb_grant"`, `pub const MAX_LIVE_GRANTS: i64 = 50`, `pub const STEP_UP_HEADER: &str = "x-ferrobase-step-up"`.
  - `pub struct NewGrant { pub group: String, #[serde(rename = "fn")] pub function: Option<String>, pub single_use: Option<bool>, pub minutes: Option<u32> }` (`Deserialize`, `deny_unknown_fields`, camelCase).
  - `pub struct CreatedGrant { pub grant: String, pub id: String, pub expires_at: i64 }` (`Serialize` camelCase; `Debug` shows `id` only).
  - `pub struct GrantView { pub id, pub group, #[serde(rename = "fn")] pub function: Option<String>, pub single_use: bool, pub created_at: i64, pub expires_at: i64 }`.
  - `impl Auth { pub fn step_up_until(&self, caller: &Caller) -> AuthResult<Option<i64>>; pub fn operator_grant_create(&self, caller: &Caller, actor: &Actor, args: NewGrant, source: &Source) -> AuthResult<CreatedGrant>; pub fn operator_grants(&self, caller: &Caller) -> AuthResult<Vec<GrantView>>; pub fn operator_grant_revoke(&self, caller: &Caller, actor: &Actor, id: &str, source: &Source) -> AuthResult<bool> }`.
- Produces (`ferrobase_auth::operator`): `pub struct OperatorEvent<'a> { pub at: i64, pub actor: &'a Actor, pub source: &'a Source, pub group: &'a str, pub function: Option<&'a str>, pub outcome: &'a str, pub extra: serde_json::Value }`; `pub fn record_operator_in(tx: &Transaction<'_>, kind: &str, event: OperatorEvent<'_>) -> Result<(), WriteError>`; `pub(crate) fn record_operator_refusal_in(tx, kind, event, bound: FailureBound) -> Result<(), WriteError>` (ruling 12); `pub const OPERATOR_EVENTS: &[(&str, &[&str])]`.

- [ ] **Step 1: Write the failing tests** in `tests/operator_grants.rs` (a `TestAuth` with `auth.roles=owner,member`, `operator.permissions={"owner":["backups"]}`; `caller_of(signed)` builds the `Caller` of a session, as `tests/revoke.rs:225-227`; a token `Caller` as `tests/app_passwords.rs:326-331`):

```rust
#[tokio::test] async fn a_fresh_session_makes_a_grant_that_is_stored_hashed() {
    // owner signs in (fresh proof); create {group: "backups", fn: "now", singleUse: true, minutes: 5}
    assert!(created.grant.starts_with("fb_grant_") && created.grant.len() == "fb_grant_".len() + 12 + 1 + 43);
    assert_eq!(created.expires_at, now + 5 * MINUTE_MS);
    // the row holds sha256(text), never the text: read _operator_grants in auth_read; no column equals the text
    let views = auth.operator_grants(&caller)?;
    assert_eq!(views.iter().map(|v| v.id.clone()).collect::<BTreeSet<_>>(), BTreeSet::from([created.id.clone()]));
    // one event operator.grant.created: detail {group:"backups", fn:"now", singleUse:true, expiresAt, grantId, outcome:"ok"};
    // the event text never contains the grant text
}
#[tokio::test] async fn a_grant_never_outlives_the_proof() {
    // stepUpMinutes 10; sign in at t, advance 8 min, create minutes:10 → expires_at == proved_at + 10 min
}
#[tokio::test] async fn grant_creation_refusals() {
    // stale proof (advance 11 min) → reauth_required; a token caller → not_allowed; impersonation → not_allowed;
    // group "restore" not held → forbidden, and one event operator.grant.created with outcome "forbidden";
    // unknown group "x", fn "Bad-Name", minutes 0 and 11 → invalid_request; the 51st live grant → too_many_grants (422)
    // a member (no group) → forbidden; a superuser may create for each group of GroupSet::all()
}
#[tokio::test] async fn each_end_path_ends_the_grants_of_the_user() {
    // for each of: sign-out of the session, R5 sign-out-all, password reset confirm, admin disable, delete,
    // key_rotate_master (with no env key) — a new user, a fresh grant, the act, then operator_grants(...) is empty
    // (for the delete: no row of the user in _operator_grants); a grant of another user stays live in each case
}
#[tokio::test] async fn a_revoke_ends_one_grant_and_writes_its_event() {
    // revoke own id → true, list empty, event operator.grant.revoked {grantId, group, outcome:"ok"};
    // revoke again → false; revoke of another user's id → false and that grant stays
}
#[tokio::test] async fn a_grant_survives_a_restart() {
    // create, auth.restart(), operator_grants(caller) still lists it (Task 3 adds the use after a restart)
}
#[tokio::test] async fn the_trim_deletes_old_grants() {
    // a grant whose expires_at is a day and a minute ago is deleted by auth.trim(); a live one stays
}
#[tokio::test] async fn refusal_events_are_bounded() {
    // throttle.accountFailures = 3: five forbidden creates in the window → 3 rows outcome "forbidden" and the newest has count 2
}
```
`tests/schema.rs`: add `_operator_grants` to `USER_ROWS_DELETED` and a `user_table!` row; `the_delete_trigger_covers_each_private_table_with_a_user_column` then covers the triggers.

- [ ] **Step 2: Run, see them fail.** `$BR cargo test -p ferrobase-auth --test integration -- operator_grants:: schema::` — FAIL on the assertions (stubs give `Ok` with wrong values: a `CreatedGrant` with an empty text and `expires_at` 0, `false`, empty lists, a `TrimReport` with `grants_deleted` 0; an `Err` that a test `?` gives back is not an assertion failure; the schema test lists `_operator_grants` with no trigger).

- [ ] **Step 3: Implement** rulings 7–9, 11, 12. `step_up_until` holds the read of `require_step_up` (`stepup.rs:344-380`) and gives `Some(proved_at + step_up_ms)` when the checks pass, `None` when the proof is stale or lacks the second factor (`session_ended` and `storage` stay errors); `require_step_up` maps `None` to its two `reauth_required` messages. `operator_grant_create` runs: kind check, `step_up_until`, `operator_groups(actor).holds(group)` (a refusal writes the bounded `forbidden` event in its own write and returns `forbidden`), then one `system_write`: count live grants of the user (`ruling 9` predicate, static SQL), insert, `record_operator_in(tx, "operator.grant.created", …)`. Live predicate used by list, count and Task 3:
  ```sql
  g.revoked_at IS NULL AND g.ended_at IS NULL AND g.expires_at > ?now AND (g.single_use = 0 OR g.used_at IS NULL)
  AND EXISTS (SELECT 1 FROM _sessions s WHERE s.id = g.session AND s.ended_at IS NULL AND s.expires_at > ?now)
  ```
  Triggers: the two delete triggers get `DELETE FROM "_operator_grants" WHERE "user" = OLD."id";`; the disable trigger `UPDATE "_operator_grants" SET "ended_at" = 0, "ended_reason" = 'disabled' WHERE "user" = OLD."id" AND "ended_at" IS NULL;`. Rotation: `UPDATE _operator_grants SET ended_at = ?1, ended_reason = 'key_rotated' WHERE ended_at IS NULL` before its `note`. Trim: `DELETE FROM _operator_grants WHERE expires_at <= ?1` with `now - DAY_MS`. Reserve `operator`.

- [ ] **Step 4: Run, see them pass.** Step 2 command; `$BR cargo test -p ferrobase-auth --test integration -- stepup:: rotate_master:: trim:: events:: sign_in:: revoke:: manage:: guard:: offboard::` (the triggers, the rotation and `FailureBound` are loaded there); `$BR cargo test -p ferrobase --test integration -- reserved_names:: auth_cli::` — PASS.

- [ ] **Step 5: Checks.** fmt; `$BR cargo clippy --workspace --all-targets -- -D warnings` (`RESERVED_PACKAGE_NAMES`); `$BR cargo clippy --workspace --lib --bins -- -D warnings`; the two rustdoc runs.

- [ ] **Step 6: Commit**
```bash
git add crates/ferrobase-auth/src/operator_grants.rs crates/ferrobase-auth/src/operator.rs crates/ferrobase-auth/src/events.rs crates/ferrobase-auth/src/schema.rs crates/ferrobase-auth/src/ops.rs crates/ferrobase-auth/src/trim.rs crates/ferrobase-auth/src/api_tokens.rs crates/ferrobase-auth/src/stepup.rs crates/ferrobase-auth/src/sessions.rs crates/ferrobase-auth/src/lib.rs crates/ferrobase-data/src/names.rs crates/ferrobase/tests/reserved_names.rs crates/ferrobase-auth/tests/operator_grants.rs crates/ferrobase-auth/tests/schema.rs crates/ferrobase-auth/tests/main.rs
git commit -m "auth: step-up grants of API tokens: the table, create, list, revoke and their ends"
```

---

### Task 3: The step-up check of an operator change

**Files:**
- Modify: `crates/ferrobase-auth/src/operator_grants.rs`
- Test: `crates/ferrobase-auth/tests/operator_step_up.rs` (new)

**Interfaces:**
- Consumes: Task 2 table, live predicate, events; Task 1 `TokenStepUp`.
- Produces:
  - `pub enum StepUpNeed { Grantable, SessionOnly }`; `pub struct OperatorCall<'a> { pub group: &'a OperatorGroup, pub function: &'a str, pub need: StepUpNeed }`.
  - `pub enum StepUpProof { Session, Grant { id: String }, NotRequired }`.
  - `pub enum GrantReason { Missing, Unknown, OtherUser, OtherScope, Expired, Used, Revoked, Ended, SessionOnly }` with `code(self) -> &'static str` (`grant_missing`, `grant_unknown`, `grant_other_user`, `grant_other_scope`, `grant_expired`, `grant_used`, `grant_revoked`, `grant_ended`, `session_only`).
  - `pub struct OperatorRefusal { pub error: AuthError, pub reason: Option<GrantReason> }`.
  - `impl Auth { pub fn operator_step_up(&self, caller: &Caller, actor: &Actor, call: OperatorCall<'_>, grant: Option<&str>, source: &Source) -> Result<StepUpProof, OperatorRefusal>; pub fn operator_grant_scope(&self, caller: &Caller, grant: &str) -> Result<GrantView, OperatorRefusal> }` (the checks with no use and no event, for `me`).

- [ ] **Step 1: Write the failing tests** (one per case the spec names; `backups` group, fn `now`; a token is `auth.api_token(superuser, &["read", "admin"])` and its `Caller` has kind `ApiToken`, `session` = token id):

```rust
#[tokio::test] async fn a_fresh_session_passes_and_a_stale_one_is_reauth_required()   // Session; after 11 min: reauth_required, reason None
#[tokio::test] async fn a_totp_user_needs_a_proof_with_the_second_factor()            // enrolled user, R8 with password only → reauth_required; R8 with code → Session
#[tokio::test] async fn a_token_with_its_grant_passes()                               // Ok(Grant{id}) ; one operator.grant.used outcome ok
#[tokio::test] async fn a_token_with_a_grant_of_another_group_is_refused()            // grant "restore", call "backups" → grant_other_scope; fn "later" vs "now" → grant_other_scope; a "settings:*" grant passes a "settings:backup" call
#[tokio::test] async fn a_token_with_an_expired_grant_is_refused()                    // advance past expiresAt → grant_expired
#[tokio::test] async fn a_single_use_grant_passes_one_time()                          // first Ok, second grant_used
#[tokio::test] async fn a_single_use_grant_passes_one_of_two_concurrent_uses() {
    // two threads of ferrobase_spawn::spawn_thread (std::thread::spawn is banned by clippy.toml), a Barrier(2),
    // each calls operator_step_up with the same grant on a clone of Arc<Auth>
    let outcomes: BTreeSet<Result<&str, &str>> = /* Ok("grant") / Err(reason code) */;
    assert_eq!(outcomes, BTreeSet::from([Ok("grant"), Err("grant_used")]));
    // exactly one operator.grant.used row with outcome "ok"
}
#[tokio::test] async fn a_revoked_grant_is_refused()                                  // grant_revoked
#[tokio::test] async fn a_grant_of_another_user_is_refused()                          // grant_other_user; the owner's grant stays unused
#[tokio::test] async fn an_ended_grant_is_refused()                                   // sign out the session that made it → grant_ended
#[tokio::test] async fn an_impersonation_session_is_not_allowed()                     // error.code == "not_allowed", reason None
#[tokio::test] async fn with_token_step_up_off_a_token_needs_no_grant() {
    // api.tokenStepUp=off: no header → NotRequired; a bad header → grant_unknown (never ignored);
    // a session still needs its proof (stale → reauth_required); SessionOnly with a token → session_only
}
#[tokio::test] async fn without_a_grant_a_token_is_refused_and_writes_no_event()      // grant_missing; no operator.% row
#[tokio::test] async fn a_text_of_another_form_is_unknown()                           // "", "fb_grant_x", an API token text, a right id with a wrong secret → grant_unknown
#[tokio::test] async fn refused_uses_write_bounded_events()                           // used/expired/other_scope: rows outcome "reauth_required" with reason
#[tokio::test] async fn a_grant_verifies_after_a_restart()                            // create, restart, use → Grant
#[tokio::test] async fn the_scope_read_uses_nothing()                                 // operator_grant_scope twice on a single-use grant → Ok both; then a use passes
```

- [ ] **Step 2: Run, see them fail.** `$BR cargo test -p ferrobase-auth --test integration -- operator_step_up::` — FAIL (stub: `Err(OperatorRefusal{storage, None})`).

- [ ] **Step 3: Implement** ruling 10. Parse the text with `api_tokens::parse(GRANT_PREFIX, text)` (`:44-58`; it wants `<prefix>_<12>_<43>`, and the API token prefix `fb_pat` never parses as `fb_grant`); read the row by id in the write; compare `sha256(text)` with `ct_eq` (`api_tokens.rs:461`); the reason order of ruling 10; `record_operator_in` for `ok`, `record_operator_refusal_in` for a refusal of a presented grant (its own write when the use write rolled back). `operator_grant_scope` runs the same checks in `auth_read`.

- [ ] **Step 4: Run, see them pass.** Step 2 command; `$BR cargo test -p ferrobase-auth --test integration -- operator_grants:: stepup::` — PASS.

- [ ] **Step 5: Checks.** fmt; `$BR cargo clippy -p ferrobase-auth --all-targets -- -D warnings`; `$BR cargo clippy --workspace --lib --bins -- -D warnings`; the two rustdoc runs.

- [ ] **Step 6: Commit**
```bash
git add crates/ferrobase-auth/src/operator_grants.rs crates/ferrobase-auth/tests/operator_step_up.rs crates/ferrobase-auth/tests/main.rs
git commit -m "auth: the step-up check of an operator change, with a grant for an API token"
```

---

### Task 4: Who reads the operator events

**Files:**
- Modify: `crates/ferrobase-auth/src/events_read.rs` (`ManagerReader` `:75-92`, `EventReader::of` `:107-117`, `manager_for_tests` `:120-124`, `MANAGER_READ` `:223-236`, `projected` `:239-243`, `event_reader_of_user` `:261-284`, `read_events` `:293-358`, with its own `is_manager` check `:301-305` that becomes "manager role or holds a group"); `crates/ferrobase-auth/src/operator.rs` (`GroupSet` derives `Debug, Clone, Default, PartialEq, Eq`: `EventReader` derives them)
- Test: `crates/ferrobase-auth/tests/events_read.rs`
- Docs: `README.md:94` ("The auth event log" bullet: the operator view)

**Interfaces:**
- Consumes: Task 1 `GroupSet::exact_and_prefixes`, `Auth::operator_groups`; Task 2 kinds and `OPERATOR_EVENTS`.
- Produces: `ManagerReader { id, role, manager: bool, groups: GroupSet }` (fields private; `EventReader::of` and `event_reader_of_user` fill them); `EventReader::manager_for_tests(id, role)` keeps its signature (`manager: true`, no groups).

- [ ] **Step 1: Write the failing tests** (roles `owner,admin,member`, managerRoles `admin`, permissions `{"member": ["backups"], "admin": ["settings:*"]}`; rows written with `record_operator_in` through a test write, as the other tests of the file seed rows):

```rust
#[tokio::test] async fn a_role_reads_the_operator_events_of_its_groups() {
    // rows: operator.grant.created {group:"backups"} by a superuser; {group:"restore"} by a superuser;
    // {group:"settings:mail"}; a sign_in of another member
    // member reader (not a manager): ids == {backups row}; R48 path and event_reader_of_user path give the same set
    // admin reader (manager + settings:*): its manager view rows ∪ {settings:mail row}
    // superuser: each row
}
#[tokio::test] async fn the_operator_view_projects_the_detail_and_blanks_another_actors_request() {
    // detail keys ⊆ {group, fn, outcome, reason, grantId, singleUse, expiresAt, runId, count}; an added key "secretish" is gone;
    // ip/userAgent/session/apiToken blank for a row of another actor, kept for the reader's own row
}
#[tokio::test] async fn a_role_with_no_group_and_no_manager_role_is_forbidden()  // as before
#[tokio::test] async fn a_reader_whose_role_changed_reads_nothing()             // the recheck of the users row holds for the operator term too
```

- [ ] **Step 2: Run, see them fail.** `$BR cargo test -p ferrobase-auth --test integration -- events_read::` — FAIL on the assertions (the member test asserts `EventReader::of(..).is_ok()` before it reads, so `forbidden` fails an assertion, not an `expect`; admin sees no operator row).

- [ ] **Step 3: Implement** ruling 13: one static statement (the manager terms behind `?12 = 1`, the operator term with the `?10`/`?11` JSON lists); `projected` uses `OPERATOR_EVENTS` for an `operator.%` kind; the "other request" column is `e.actor IS NOT ?8` for an operator row.

- [ ] **Step 4: Run, see them pass.** Step 2 command; `$BR cargo test -p ferrobase-auth --test integration -- audit_actor:: impersonation::`; `$BR cargo test -p ferrobase --test integration -- auth_events_call:: auth_cli::` — PASS.

- [ ] **Step 5: Checks.** fmt; `$BR cargo clippy --workspace --all-targets -- -D warnings` (`EventReader`); `$BR cargo clippy --workspace --lib --bins -- -D warnings`; the two rustdoc runs.

- [ ] **Step 6: Commit**
```bash
git add crates/ferrobase-auth/src/events_read.rs crates/ferrobase-auth/src/operator.rs crates/ferrobase-auth/tests/events_read.rs README.md
git commit -m "auth: a role reads the operator events of its groups"
```

---

### Task 5: The run table `_operator_runs`

**Files:**
- Create: `crates/ferrobase-data/src/operator_runs.rs`
- Modify: `crates/ferrobase-data/src/lib.rs` (`pub mod operator_runs;`, name order), `crates/ferrobase-data/src/database.rs:4470` (DDL after `PACKAGE_OPS_DDL`), `crates/ferrobase-data/src/package_ops.rs` (new `ops_page_on` and `Database::ops_page`, beside `ops_on` `:227-233` and `Database::ops` `:324-338`, used by Task 8), `crates/ferrobase/tests/reserved_names.rs` (`NAMED_CORE_TABLES` gets `_operator_runs`)
- Test: `crates/ferrobase-data/tests/operator_runs.rs` (new), `crates/ferrobase-data/tests/package_ops.rs` (the page)

**Interfaces:**
- Produces (`ferrobase_data::operator_runs`):
  - `pub const OPERATOR_RUNS_DDL: &str`; `RUN_PROGRESS_BYTES = 16 * 1024`, `RUN_RESULT_BYTES = 64 * 1024`, `RUNS_KEEP_DAYS = 90`, `RUNS_KEEP_COUNT = 10_000`, `RUNS_PAGE_MAX = 100`, `RUNS_PAGE_DEFAULT = 50`.
  - `pub enum RunState { Queued, Running, Done, DoneWithErrors, Failed, Interrupted }` (serde snake_case, `as_str`, `is_active`); `pub enum RunCredential { Session, Token, Cli, System }`.
  - `pub struct RunLinks { pub package_op: Option<String>, pub backup_set: Option<String> }`; `pub struct NewRun { pub group, pub function, pub actor, pub credential: RunCredential, pub state: RunState, pub links: RunLinks }`; `pub struct RunChange { pub state, pub step, pub progress: Option<Value>, pub result: Option<Value>, pub error: Option<String>, pub links: Option<RunLinks> }` (each `Option`, `Default`).
  - `pub struct RunRow { id, group, #[serde(rename = "fn")] function, actor, credential, state, step, rev: u64, progress, result, error, links, created_at, updated_at, ended_at }` (`Serialize` camelCase).
  - `pub enum RunReader { All, Of { actor: String, exact: Vec<String>, prefixes: Vec<String> } }`; `pub fn visible(row: &RunRow, reader: &RunReader) -> bool`.
  - `pub fn run_begin_on(conn, &NewRun, now_ms) -> Result<RunRow, WriteError>` (also the trim, ruling 16); `pub fn run_change_on(conn, id, &RunChange, now_ms) -> Result<RunRow, WriteError>`; `pub fn run_on(conn, id) -> rusqlite::Result<Option<RunRow>>`; `pub fn runs_page_on(conn, group: Option<&str>, before: Option<&str>, limit: u32, reader: &RunReader) -> rusqlite::Result<(Vec<RunRow>, Option<String>)>`; `pub fn interrupt_runs_on(conn, now_ms) -> Result<Vec<String>, WriteError>` (marking + trim); `Database::{run_begin, run_change, run, runs_page, interrupt_runs}` wrappers (`system_write` / `with_reader`).
  - `ferrobase_data::package_ops::ops_page_on(conn, before: Option<&str>, limit: u32) -> rusqlite::Result<(Vec<OpRow>, Option<String>)>` and `Database::ops_page`.

- [ ] **Step 1: Write the failing tests:**

```rust
#[test] fn a_run_begins_at_rev_1_and_each_change_adds_one() {
    // begin running → rev 1, ended_at None; change {step:"build", progress:{"done":1}} → rev 2; change {state: Done, result:{…}} → rev 3, ended_at Some(now)
    // a change of the ended run → code "run_ended"; an unknown id → "run_not_found"
}
#[test] fn the_json_fields_have_their_caps()  // progress of RUN_PROGRESS_BYTES + 1 → "run_too_large"; result of RUN_RESULT_BYTES + 1 → same; at the cap → ok
#[test] fn the_page_is_newest_first_by_reader_and_group() {
    // 5 runs: actor a group backups ×2, actor b group packages ×2, actor c group settings:mail
    // reader Of{actor:a, exact:[], prefixes:[]} → ids of a only; Of{b, exact:["backups"]} → a's ∪ b's; Of{c, prefixes:["settings:"]} → c's
    // group filter; limit 2 then before=next → the rest; next None on the last page (compare id sets)
}
#[test] fn the_start_marks_active_runs() {
    // queued and running runs → interrupted (error "interrupted"); an ended run stays
}
#[test] fn a_run_of_a_committed_op_copies_its_mark() {
    // op_begin + op_set(step "committed") + interrupt_ops_on → op done_with_errors; a running run with links.package_op = that id
    // → interrupt_runs_on gives done_with_errors; a run linked to an op that ended "done" → done
}
#[test] fn a_run_survives_a_reopen()  // begin, close the Database, open again: run(id) is the same row (state running); then interrupt_runs marks it
#[test] fn the_trim_keeps_90_days_and_10000_runs() {
    // ended runs at now-91d and now-89d, one active at now-91d → the 91-day ended row goes, the other two stay;
    // the count cut is tested with RUNS_KEEP_COUNT + 2 ended rows inserted in one transaction → the 2 oldest ids go
}
#[test] fn the_op_page_is_newest_first()       // package_ops.rs: 3 ops, limit 2 → newest two, next = 2nd id; before=next → the oldest
```

- [ ] **Step 2: Run, see them fail.** `$BR cargo test -p ferrobase-data --test integration -- operator_runs:: package_ops::the_op_page_is_newest_first` — FAIL.

- [ ] **Step 3: Implement** rulings 14–16 with static statements; the reader filter as `(?r_all = 1 OR actor = ?a OR group_name IN (SELECT value FROM json_each(?e)) OR EXISTS (SELECT 1 FROM json_each(?p) p WHERE substr(group_name, 1, length(p.value)) = p.value))`; ids from `crate::jobs::new_job_id(now_ms, None, &self.next_job)` (as `Database::op_begin`, `package_ops.rs:265-271`; `jobs` is a private module of the crate); the page asks `limit + 1` rows and gives `next` as in `read_events`.

- [ ] **Step 4: Run, see them pass.** Step 2 command; `$BR cargo test -p ferrobase-data --test integration -- package_ops:: database::` (the open runs each DDL); `$BR cargo test -p ferrobase --test integration -- reserved_names:: base_set::` — PASS.

- [ ] **Step 5: Checks.** fmt; `$BR cargo clippy -p ferrobase-data -p ferrobase --all-targets -- -D warnings`; `$BR cargo clippy --workspace --lib --bins -- -D warnings`; the two rustdoc runs.

- [ ] **Step 6: Commit**
```bash
git add crates/ferrobase-data/src/operator_runs.rs crates/ferrobase-data/src/lib.rs crates/ferrobase-data/src/database.rs crates/ferrobase-data/src/package_ops.rs crates/ferrobase-data/tests/operator_runs.rs crates/ferrobase-data/tests/package_ops.rs crates/ferrobase-data/tests/main.rs crates/ferrobase/tests/reserved_names.rs
git commit -m "data: the run table of operator functions, its start marks and its trim"
```

---

### Task 6: The operator routes: checks, log line, `me`, grants, the test change

**Files:**
- Create: `crates/ferrobase/src/operator_http/mod.rs`, `access.rs`, `grants.rs`, `test_routes.rs` (`#[cfg(feature = "test-support")]`)
- Modify: `crates/ferrobase/src/lib.rs` (`pub mod operator_http;`), `crates/ferrobase/src/data_http/mod.rs` (`DataApi` field `operator: Option<Arc<OperatorService>>` and `with_operator`; `router` (`:146-162`) merges `operator_http::routes()` before the catch-alls; `request_id`, `now`, `caller_of`, `read_body`, `finish_unread`, `json_answer`, `credential_of`, `rate_limited`, `REQUEST_ID`, the type `Refusal`, and the fields (or `pub(crate)` accessors) `caller`, `plain_http`, `clock`, `limits`, `backend` become `pub(crate)`), `crates/ferrobase/src/instance.rs:478-492` (the service with `Arc::downgrade(&mail)`, `mail` of `:335`), `crates/ferrobase/src/dev/session.rs:1989-1998` (the service with the dev auth source `DevCallers::auth()`, `:910-929`, through `shared.callers`)
- Modify: `crates/ferrobase-auth/src/sessions.rs:1439` (`source_of`, now `pub(crate)` → `pub`)
- Test: `crates/ferrobase/tests/operator_api.rs` (new), `crates/ferrobase/tests/common/operator_scene.rs` (new; `mod` in `tests/common/mod.rs`)
- Docs: `README.md`: new section "Operator functions for an app" after "The v1 API" (`:1535-1586`; namespace, checks, groups, `me`, grants, the header, reasons, the log line); "The scopes of an API token" table (`:127-158`): a row "v1 `operator/*` reads: `read` and `admin`; `DELETE operator/grants/<id>`: `admin`; `POST operator/grants`: a session only"; "The v1 API" error table gets `reauth_required` (403) with `reason`.

**Interfaces:**
- Consumes: Tasks 1–3 (`operator_groups`, `operator_grant_*`, `operator_step_up`, `operator_grant_scope`, `step_up_until`, `STEP_UP_HEADER`); `data_http` helpers.
- Produces:
  - `pub type AuthSource = Arc<dyn Fn() -> Option<Arc<Auth>> + Send + Sync>`.
  - `pub struct OperatorService` with `pub fn new(auth: AuthSource) -> OperatorService`. Each later builder comes with the task that reads its field, so no field is dead code in a commit: Task 7 adds `with_board(Arc<RunBoard>)`, `with_poll_wait(Duration)`, `with_max_waiting(usize)`; Task 8 `with_data_dir(PathBuf)`; Task 9 `with_config(ConfigSnapshot)`.
  - `pub(crate) fn routes() -> Router<Arc<DataApi>>`.
  - `pub(crate) struct OperatorCaller { identity: Identity, caller: Caller, actor: Actor, groups: GroupSet, credential: String, client: IpAddr, source: Source }` from `access::checked(api, route, parts, peer) -> Result<OperatorCaller, Refusal>` (ruling 3).
  - `pub(crate) fn refusal_of(refusal: &OperatorRefusal, request_id: &str) -> Response` (`reason` in the body).
  - `OpRoute` enum with `name()` and `need()` (ruling 2); the variants of the test routes are behind `cfg(feature = "test-support")`.

- [ ] **Step 1: Write the failing tests.** `operator_scene.rs`: a `TestAuth` (roles `owner,member`, permissions `{"member": ["backups"]}`), a `DataApi` over `BackendSource = || None`, `AuthRouteCaller::of(auth)`, the auth's `TestClock`, and `.with_operator(OperatorService::new(...))`; `send(method, path, bearer, headers, body) -> (status, headers, Value)` from a loopback peer (as `files_scene.rs:296-299`, `send_from` `:480-…`); tasks it starts go through `ferrobase_spawn::spawn`; a `tracing` capture of target `ferrobase::operator_api` (`ferrobase_testlog`). Tests in `operator_api.rs`:

```rust
#[tokio::test] async fn me_gives_the_user_the_groups_and_the_proof() {
    // superuser session: groups == GroupSet::all() names (set), stepUp.validUntil == proved_at + 10 min, grant null
    // member session after 11 min: groups {"backups"}, stepUp.validUntil null; X-Request-Id present
}
#[tokio::test] async fn each_route_refuses_before_the_body() {
    // for each (method, path) of ruling 2 but me/grants.list/revoke/runs: a member with no group → 403 forbidden;
    // a body of 2 MiB that never ends (a stream that sends 1 frame and waits) still gets 403 at once (the body is not read)
}
#[tokio::test] async fn a_token_needs_admin_and_read_and_a_superuser() {
    // token ["read"] → insufficient_scope; ["admin"] on GET me → insufficient_scope (read); ["read","admin"] of a superuser → 200;
    // then set_superuser off → 403 forbidden with "only while the user is a superuser"
}
#[tokio::test] async fn an_impersonation_session_is_not_allowed_on_each_route()   // every route of ruling 2 → 403 not_allowed
#[tokio::test] async fn a_grant_is_made_listed_and_revoked_over_http() {
    // POST grants {group:"backups"} as the superuser session → 201 {grant, id, expiresAt}; GET grants → [{id, group, fn:null, …}] with no "grant" key;
    // DELETE grants/<id> → 204; DELETE again → 404 not_found; POST grants as a token → 403 not_allowed;
    // POST grants with an unknown body key → 400 invalid_request; as member for "restore" → 403 forbidden (after the body)
}
#[tokio::test] async fn the_test_change_runs_the_step_up_check() {
    // session fresh → {proof:"session"}; stale → 403 reauth_required, reason absent
    // token + header of a "backups" grant → {proof:"grant"}; header twice → 400 invalid_request;
    // token + grant of "restore" → 403 reauth_required reason "grant_other_scope"; no header → reason "grant_missing"
    // with api.tokenStepUp=off (a second scene): no header → {proof:"notRequired"}
    // sessionOnly:true with a token → reason "session_only"
}
#[tokio::test] async fn a_demoted_token_user_is_forbidden_before_the_grant_is_read() {
    // single-use grant; set_superuser off; test change with token+grant → 403 forbidden; set_superuser on; same request → proof grant (the grant was not used)
}
#[tokio::test] async fn me_shows_the_scope_of_a_grant_header()     // token + grant → grant {id, group:"backups", fn, expiresAt}; a used single-use → 403 reason grant_used
#[tokio::test] async fn the_log_line_names_no_secret() {
    // each line: event operator_api, route name ∈ ruling 2 set, group, status, code, credential token:<id>/session:<id>;
    // no line holds the grant text, the bearer, or the body text
}
#[tokio::test] async fn an_unknown_operator_path_is_logged_by_the_operator_api()  // GET operator/nope → 404 not_found, route "unknown", target ferrobase::operator_api; GET records stays data_api
```

- [ ] **Step 2: Run, see them fail.** `$BR cargo test -p ferrobase --test integration -- operator_api::` — FAIL on the status assertions (the stubs `OperatorService::new` and `with_operator` exist and merge no route: 404 from `data_http::unknown`).

- [ ] **Step 3: Implement** rulings 2, 3, 21, 22, 23. Each handler builds `OperatorCaller` with `access::checked`, then (POST) `read_body`, then runs the auth call through `ferrobase_log::spawn_blocking` holding the `InFlight` place (as `run_held`). The `Caller` of an identity is `{user: identity.user.id, session: binding id, kind, scopes}`. `Source` from `source_of(&Request {ip: client, user_agent: User-Agent header cut to 256 chars, browser: Origin present})` (`Request` is `ferrobase_auth::service::Request`, `service.rs:122-129`). A refusal is `ApiError` (`reauth_required` adds `reason`). With `operator: None` every operator path is 404 `not_found`. Wire Instance and dev.

- [ ] **Step 4: Run, see them pass.** Step 2 command; `$BR cargo test -p ferrobase --test integration -- files_v1:: remote_scopes:: remote_records:: remote_call:: dev_session:: readme::` (the v1 router, the instance and the dev wiring still answer; the README) — PASS.

- [ ] **Step 5: Checks.** fmt; `$BR cargo clippy --workspace --all-targets -- -D warnings` (`DataApi`); `$BR cargo clippy --workspace --lib --bins -- -D warnings` (the test route and its `OpRoute` variants are absent there); the two rustdoc runs.

- [ ] **Step 6: Commit**
```bash
git add crates/ferrobase/src/operator_http crates/ferrobase/src/lib.rs crates/ferrobase/src/data_http/mod.rs crates/ferrobase/src/instance.rs crates/ferrobase/src/dev/session.rs crates/ferrobase-auth/src/sessions.rs crates/ferrobase/tests/operator_api.rs crates/ferrobase/tests/common/operator_scene.rs crates/ferrobase/tests/common/mod.rs crates/ferrobase/tests/main.rs README.md
git commit -m "serve: the operator routes of the v1 API: the checks, me and the step-up grants"
```

---

### Task 7: Runs: the notifier, the long-poll, the list, the start marks

**Files:**
- Create: `crates/ferrobase/src/operator_http/runs.rs`
- Modify: `crates/ferrobase/src/operator_http/mod.rs`, `test_routes.rs` (`POST _test/runs` begins a run as the caller with `{group, fn, state?, packageOp?}`; `POST _test/runs/{id}` applies `{state?, step?, progress?, result?}`; both through `RunBoard`), `crates/ferrobase/src/instance.rs` (one `RunBoard`, given to the service with `with_board`; `database.interrupt_runs()` after `crate::start` gives the open database (`:289-319`) and before the router serves; each marked id is one `warn` line `operator_run_interrupted`; a `WriteError::ReadOnly` of it is one `warn` line and the start goes on, as `audit_trim` treats it — the rows are marked at the next start), `crates/ferrobase/src/dev/session.rs` (dev: a `RunBoard` with no marking)
- Test: `crates/ferrobase/tests/operator_runs.rs` (new)
- Docs: README "Operator functions for an app": runs, the long-poll, the 25 s bound, the 202 handle, visibility, the start marks, retention.

**Interfaces:**
- Consumes: Task 5 (`Database::{run_begin, run_change, run, runs_page, interrupt_runs}`, `RunReader`, `visible`); Task 6 service and checks.
- Produces: `pub struct RunBoard` with `pub fn new() -> Arc<RunBoard>`, `pub fn begin(&self, db: &Database, NewRun) -> Result<RunRow, WriteError>`, `pub fn change(&self, db: &Database, id: &str, RunChange) -> Result<RunRow, WriteError>` (both `pub`: ruling 17), `pub(crate) fn subscribe(&self) -> watch::Receiver<u64>`, `pub fn waiting(&self) -> watch::Receiver<usize>` (the gauge; tests wait on it), `pub const POLL_WAIT: Duration = Duration::from_secs(25)`, `pub const MAX_WAITING_POLLS: usize = 256`; the builders `OperatorService::{with_board, with_poll_wait, with_max_waiting}`; `RunReader` of an `OperatorCaller` (`All` for a superuser). The seam `RunBoard::hold_after_read_for_tests()` and its gate in the poll are behind `cfg(feature = "test-support")`.

- [ ] **Step 1: Write the failing tests** (the scene of Task 6 with its `TestClock`; a run made by `POST _test/runs`):

```rust
#[tokio::test] async fn a_poll_with_no_since_or_an_older_rev_answers_at_once()      // rev 1; since=0 → rev 1; no since → rev 1
#[tokio::test] async fn a_poll_answers_when_the_run_changes() {
    // spawn GET runs/<id>?since=1; board.waiting().wait_for(|n| *n == 1) under HANG_GUARD; POST _test/runs/<id> {step:"x"} → the poll gives rev 2
}
#[tokio::test] async fn a_poll_answers_the_same_row_at_the_bound() {
    // spawn the poll; wait for waiting == 1; clock.advance(POLL_WAIT) → 200 with rev 1; waiting goes back to 0
}
#[tokio::test] async fn a_change_between_the_read_and_the_wait_is_not_lost() {
    // a board test seam: `RunBoard::hold_after_read_for_tests()` gives a gate that the poll waits on after its read; change the run, open the gate → rev 2 at once (no clock move)
}
#[tokio::test] async fn polls_count_in_the_credential_limit() {
    // with_limits(in_flight: 2): two polls wait; a third request of the same credential → 429 rate_limited; another credential → 200
}
#[tokio::test] async fn beyond_the_waiting_cap_a_poll_is_busy()   // a scene with MAX_WAITING_POLLS injected as 1 (builder `with_max_waiting`): second poll → 503 server_busy, Retry-After 1
#[tokio::test] async fn a_run_is_read_by_its_actor_a_superuser_and_its_group() {
    // run of group "backups" by a superuser; member with backups → 200; a role with none → 404 not_found; a list as that role → no row
}
#[tokio::test] async fn the_list_pages_newest_first()           // 3 runs; limit=2 → 2 newest + next; before=next → 1; limit=101 → 400 invalid_request; group filter
#[tokio::test] async fn an_unknown_run_is_not_found_and_a_bad_since_is_invalid()   // since=-1, since=x → 400
#[test] fn a_restart_marks_the_runs_left_active() {
    // process test: serve the example (common::example_copy, --port 0); begin a running run through ferrobase_data on the
    // data dir while stopped (Database::open on <data>/db) ; start serve; GET runs/<id> as a superuser token → state "interrupted"
}
```

- [ ] **Step 2: Run, see them fail.** `$BR cargo test -p ferrobase --test integration -- operator_runs::` — FAIL on the assertions (stubs: the run routes answer `{}`/404, `waiting()` stays 0 so a test waits on it only under `HANG_GUARD`, the start marks nothing).

- [ ] **Step 3: Implement** rulings 15, 17, 18. The poll: parse `since` (u64), `subscribe()`, gauge guard (`Drop` decrements; refuse past `max_waiting`), read row on a blocking thread, answer when `since` is none or `rev > since`, else `before(api.clock, remaining, changed())` in a loop with one deadline from the first read; the `InFlight` place is held by the handler for the whole wait.

- [ ] **Step 4: Run, see them pass.** Step 2 command; `$BR cargo test -p ferrobase --test integration -- operator_api:: files_v1:: dev_session:: shard_open:: readme::` (the instance start, an org of a shard, the dev wiring, the README) — PASS.

- [ ] **Step 5: Checks.** fmt; `$BR cargo clippy -p ferrobase --all-targets -- -D warnings`; `$BR cargo clippy --workspace --lib --bins -- -D warnings` (`RunBoard::begin`/`change` have no product caller in PR 2); the two rustdoc runs.

- [ ] **Step 6: Commit**
```bash
git add crates/ferrobase/src/operator_http/runs.rs crates/ferrobase/src/operator_http/mod.rs crates/ferrobase/src/operator_http/test_routes.rs crates/ferrobase/src/instance.rs crates/ferrobase/src/dev/session.rs crates/ferrobase/tests/operator_runs.rs crates/ferrobase/tests/main.rs README.md
git commit -m "serve: operator runs: the long-poll, the list and the marks at the start"
```

---

### Task 8: The reads of packages, package operations, backups and MFA

**Files:**
- Create: `crates/ferrobase/src/operator_http/reads.rs`
- Modify: `crates/ferrobase-auth/src/service.rs:753` (beside `pub(crate) fn extra_ops`: `pub fn extra_ops_handle(&self) -> Option<Arc<dyn ExtraOps>>`), `crates/ferrobase-js/src/pool.rs:1047-1049` (beside `current_bundle`: `pub fn current_build(&self) -> ferrobase_data::BuildIdentity`, a clone of `self.shared.current().bundle.build`), `crates/ferrobase/src/data_http/mod.rs` (`ApiBackend` `:69-76` gets `pub build: BuildIdentity`), `crates/ferrobase/src/instance.rs:481-488` (`build: live.current().pool.current_build()`) and `crates/ferrobase/src/dev/session.rs:851-854` (`build: backend.pool.current_build()`), `crates/ferrobase/src/backup_service.rs` (`pub(crate) async fn list_pre_migration(data: &Path) -> Result<Value, AuthError>`; the set loop of `list_locked` `:356-375` becomes a shared `sets_json(target, key)`), `crates/ferrobase/src/operator_http/mod.rs` (`with_data_dir`, set in `Instance::open_in` from `spec.data`)
- Test: `crates/ferrobase/tests/operator_reads.rs` (new)
- Docs: README "Operator functions for an app": the read table.

**Interfaces:**
- Consumes: Task 5 `Database::ops_page`; Task 6 checks; G85 `Bundle::build`.
- Produces: answers `GET packages` → `{packages: [{name, version, origin, kind, source, grants: {asked, granted}, state}], build: BuildIdentity, server: {version}}`; `GET packages/ops` → `{ops, next}`; `GET packages/{name}/grants` → the `package.grants` answer; `GET backups` → `{sets}`; `GET mfa` → `{requireMfa}`.

- [ ] **Step 1: Write the failing tests** (process tests on `remote_support::RemoteApp::start()`, a superuser made with `auth set-superuser --on` and a token `["read", "admin"]`; the role cases on a `serve` with `--set auth.roles=owner,member --set 'operator.permissions={"member":["backups"]}'`):

```rust
#[test] fn packages_give_the_live_set_the_build_and_the_server_version() {
    let names: BTreeSet<&str> = body["packages"].as_array().unwrap().iter().map(|p| p["name"].as_str().unwrap()).collect();
    assert_eq!(names, /* the set of `ferrobase package list --json` of the same data dir */);
    assert_eq!(body["server"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(body["build"]["server"]["version"], env!("CARGO_PKG_VERSION"));
    assert!(body["build"]["packages"].as_object().unwrap().contains_key("notes"));
    // each package has grants.asked and grants.granted (objects)
}
#[test] fn package_grants_and_ops_pages() {
    // GET packages/notes/grants == the control op answer (`ferrobase package grants notes --json` result); unknown name → 404 package_not_installed
    // ops: after one `ferrobase package grant …` op (as in grants_ops.rs), {ops:[…], next:null}; limit=0 and limit=101 → 400
}
#[test] fn backups_list_the_target_and_the_pre_migration_sets() {
    // `backup now` via the control socket; GET backups → one set id equal to `ferrobase backup list --json`; from=pre-migration → the sets of
    // <data>/backups/pre-migration (an install op makes one, as backup_pre_migration.rs does); from=other → 400 invalid_request
}
#[test] fn mfa_gives_require_mfa()                // false; `auth settings set requireMfa true` → true
#[test] fn a_member_with_backups_reads_backups_only() // backups 200; packages, mfa → 403 forbidden
#[tokio::test] async fn a_server_with_no_backup_service_is_unavailable_here() // the scene of Task 6 (no extra ops) → GET backups 503 unavailable_here, GET packages 503
```

- [ ] **Step 2: Run, see them fail.** `$BR cargo test -p ferrobase --test integration -- operator_reads::` — FAIL on the status assertions (Task 6 answers 404 `not_found` for these paths through `operator/{*rest}`).

- [ ] **Step 3: Implement** ruling 19. The extra ops run with the caller's `Actor`; `unknown_op` (400 from `run_extra`) → 503 `unavailable_here`; another `AuthError` keeps its code and status. The page query: `before` ≤ 64 bytes, `limit` 1..=100.

- [ ] **Step 4: Run, see them pass.** Step 2 command; `$BR cargo test -p ferrobase --test integration -- backup_service:: backup_cli:: backup_pre_migration:: grants_ops:: package_command:: build_identity:: operation_ota:: files_v1:: dev_session:: dev_backend::` (`ApiBackend`, the build identity and the backup sets are loaded there); `$BR cargo test -p ferrobase-js --test integration -- pool:: shared_pool::` (the pool) — PASS.

- [ ] **Step 5: Checks.** fmt; `$BR cargo clippy --workspace --all-targets -- -D warnings` (`Pool`, `ApiBackend`); `$BR cargo clippy --workspace --lib --bins -- -D warnings`; the two rustdoc runs.

- [ ] **Step 6: Commit**
```bash
git add crates/ferrobase/src/operator_http/reads.rs crates/ferrobase/src/operator_http/mod.rs crates/ferrobase-auth/src/service.rs crates/ferrobase-js/src/pool.rs crates/ferrobase/src/data_http/mod.rs crates/ferrobase/src/instance.rs crates/ferrobase/src/dev/session.rs crates/ferrobase/src/backup_service.rs crates/ferrobase/tests/operator_reads.rs crates/ferrobase/tests/main.rs README.md
git commit -m "serve: the operator reads of packages, package operations, backups and MFA"
```

---

### Task 9: The settings read

**Files:**
- Create: `crates/ferrobase/src/config_view.rs` (the `Entry` work of `config show`, moved: `Entry` `config_command.rs:125-147`, `Defaults` `:432-446`, `entries` `:448-469`, `entry` `:471-490`, `provider_secrets` `:492-…`, `default_of` `:559-709`, `auth_default` `:710-…`; `entries` reads the layers itself through `serve_settings::layers`, so `key_views` takes the snapshot's layers in place of that read), `crates/ferrobase/src/operator_http/settings_read.rs`
- Modify: `crates/ferrobase/src/config_command.rs` (calls `config_view`), `crates/ferrobase/src/lib.rs` (`pub mod config_view;`; `start` `:1473-…` builds the `ConfigSnapshot` from `package_layers` `:1505` and the registry with the package keys, and `Started` `:1284-…` gets a field `config`), `crates/ferrobase/src/instance.rs` (`Instance::open_in` takes `config` out of `Started` `:289-319` and gives it to `with_config`), `crates/ferrobase/src/operator_http/mod.rs`
- Test: `crates/ferrobase/tests/operator_settings_read.rs` (new); `crates/ferrobase/tests/config_cli.rs` stays green (no output change)
- Docs: README "Operator functions for an app": the settings read, the sections, `source` values.

**Interfaces:**
- Consumes: Task 1 `Section`, `GroupSet`; Task 6 checks.
- Produces: `pub struct ConfigSnapshot { pub layers: Layers, pub registry: Registry, pub data: PathBuf }`; `config_view::key_views(snapshot: &ConfigSnapshot, packages: &[Package]) -> anyhow::Result<Vec<KeyView>>` with `pub struct KeyView { key: String, value: Option<Value>, secret: bool, source: SourceKind, set: bool }`, where `SourceKind` is a new enum of the binary (the mapping of ruling 20 from `ferrobase_config::Source`; no such type exists now); `section_of(key: &str) -> Option<Section>`.

- [ ] **Step 1: Write the failing tests** (a `serve` of the example with `--set auth.roles=owner,member`, `--set backup.keep=7` (a backup key), the env value of the secret `mail.smtp.password` (`mail_settings.rs:107`), permissions `{"member": ["settings:backup"], "owner": ["settings:*", "secrets:mail"]}`; members signed in through `remote_support`):

```rust
#[test] fn a_section_group_sees_only_its_section() {
    let keys: BTreeSet<&str> = /* member's answer keys */;
    assert!(keys.iter().all(|k| k.starts_with("backup.")) && !keys.is_empty());
    assert!(body["keys"].as_array().unwrap().iter().all(|k| k["secret"] == false));
}
#[test] fn the_star_group_sees_each_section_and_secrets_need_their_group() {
    // owner: keys ⊇ {"api.tokenStepUp", "auth.stepUpMinutes", "backup.keep"}; no key starting with http., tls., serverCode., storage., files., log.
    // the mail secret: {secret:true, value:null, set:true, source:"env", writable:false, appliesAt:"now"}; no `backup.s3.secretAccessKey` (no `secrets:backup`)
    // backup.keep: {value: 7, source:"flag", set:true, appliesAt:"restart"}; api.tokenStepUp: {value:"required", source:"default", set:false}
}
#[test] fn no_answer_holds_a_secret_value()      // the env value text is in no answer body
#[test] fn a_caller_with_no_settings_group_is_forbidden()   // a role with only backups → 403
#[test] fn a_superuser_sees_each_listed_section()           // ⊇ owner's set, and secrets of each section
```

- [ ] **Step 2: Run, see them fail.** `$BR cargo test -p ferrobase --test integration -- operator_settings_read::` — FAIL on the assertions (stub: `GET settings` answers `{keys: []}` for a caller with a group).

- [ ] **Step 3: Implement** ruling 20. `key_views` is the code of `config show` without the printing; `config show` keeps its output byte for byte (its tests check it). Secrets come from `auth.secrets().list(&auth)` (`crates/ferrobase-auth/src/config_secrets.rs:330-…`; `SecretView` `:57-79`): `source` of a `SecretView` (`SecretSource::{Env, EnvFile, Database}`, serialized `env`/`.env`/`database`) maps to `env`/`dotenv`/`database`; `restart_needed` → `appliesAt: "restart"`; a view with `unknown: true` is left out.

- [ ] **Step 4: Run, see them pass.** Step 2 command; `$BR cargo test -p ferrobase --test integration -- config_cli:: config_secret_cli:: serve_settings:: shard_open:: settings::` (the start that now builds the snapshot, an org of a shard) — PASS.

- [ ] **Step 5: Checks.** fmt; `$BR cargo clippy -p ferrobase --all-targets -- -D warnings`; `$BR cargo clippy --workspace --lib --bins -- -D warnings`; the two rustdoc runs.

- [ ] **Step 6: Commit**
```bash
git add crates/ferrobase/src/config_view.rs crates/ferrobase/src/operator_http/settings_read.rs crates/ferrobase/src/operator_http/mod.rs crates/ferrobase/src/config_command.rs crates/ferrobase/src/lib.rs crates/ferrobase/src/instance.rs crates/ferrobase/tests/operator_settings_read.rs crates/ferrobase/tests/main.rs README.md
git commit -m "serve: the operator read of the settings, by section"
```

---

### Task 10: The client module `@ferrobase/client/operator`

**Files:**
- Create: `client/src/operator.ts`, `client/tests/operator.test.ts`
- Modify: `client/package.json` (exports `"./operator": "./src/operator.ts"`, after `"./manifest"`)
- Docs: README "Operator functions for an app": the client part, one example (step up with `auth.reauth`, `createGrant`, give the grant to a script; a screen polls `run(id, { since })`).

**Interfaces:**
- Consumes: the routes of Tasks 6–9 and their answers.
- Produces (TS):
  ```ts
  export interface OperatorOptions { fetch(input: string, init?: RequestInit): Promise<Response>; grant?: string }
  export type OperatorGroupName = 'packages' | 'grants' | 'backups' | 'restore' | 'mfa' | `settings:${string}` | `secrets:${string}`
  export interface Operator {
      me(): Promise<OperatorMe>
      packages(): Promise<OperatorPackages>
      packageOps(page?: { before?: string; limit?: number }): Promise<OperatorPage<'ops', PackageOp>>
      packageGrants(name: string): Promise<PackageGrants>
      backups(from?: 'target' | 'pre-migration'): Promise<{ sets: BackupSet[] }>
      settings(): Promise<{ keys: OperatorSetting[] }>
      mfa(): Promise<{ requireMfa: boolean }>
      createGrant(args: { group: OperatorGroupName; fn?: string; singleUse?: boolean; minutes?: number }): Promise<CreatedGrant>
      grants(): Promise<GrantView[]>
      revokeGrant(id: string): Promise<void>
      run(id: string, options?: { since?: number; signal?: AbortSignal }): Promise<OperatorRun>
      runs(query?: { group?: string; before?: string; limit?: number }): Promise<OperatorPage<'runs', OperatorRun>>
      withGrant(grant: string): Operator
  }
  export function createOperator(options: OperatorOptions): Operator
  export const GRANT_REASONS: ReadonlySet<string>   // the nine reason codes of Task 3
  ```
  `BuildIdentity` comes from `@ferrobase/client/build-identity` (G85). Each type is `readonly`.

- [ ] **Step 1: Write the failing tests** (`client/tests/operator.test.ts`, against `startAuthServer({ set: ['auth.roles=owner,member', 'operator.permissions={"member":["backups"]}'] })`, a superuser `root` and a member, as `tests/auth-admin.test.ts:13-35`; time moves with `server.advanceClock`):

```ts
it('me gives the groups and the proof', ...)              // root: new Set(me.groups) equals the seven names; stepUp.validUntil is a number
it('a member is forbidden on packages', ...)              // codeOf(member.packages()) === 'forbidden'
it('a grant works for a token and its reason shows', ...) // root.createGrant({group:'backups', singleUse:true}); a token of root (server.cli api-token create, scopes read admin);
    // createOperator({ fetch: bearerFetch(token) }).withGrant(g.grant).me() → grant.group === 'backups';
    // a second operator with a 'restore' grant → error.code 'reauth_required', error.reason 'grant_other_scope'
it('grants lists and revokes', ...)                       // ids as a set; revokeGrant; grants() empty
it('run polls until the run changes', ...)                // no run route without test-support writes in the client: assert codeOf(root.run('01J0000000000000000000000')) === 'not_found'
it('settings shows the api section', ...)                 // keys has api.tokenStepUp with value 'required'
```
and type checks in the same file (`// @ts-expect-error` on `createGrant({ group: 'nope' })` and on an assignment to `me.groups`).

- [ ] **Step 2: Run, see them fail.** First write `client/src/operator.ts` with the types and a `createOperator` whose functions resolve to wrong values (`me()` → `{ user: null, groups: [], … }`, `grants()` → `[]`, each other → `{}`), and the export in `client/package.json`, so the file loads and the tests fail on their `expect`s (a missing module fails the load, not an assertion). `$BR sh -c 'cargo build --release -p ferrobase && cargo build --release -p ferrobase --features test-support --bin ferrobase-test && cd client && pnpm install --frozen-lockfile && pnpm exec vitest run tests/operator.test.ts'` (both binaries: `server.cli` runs `target/release/ferrobase`) — FAIL on the assertions.

- [ ] **Step 3: Implement** ruling 24 with one private `request(method, path, body?)` over `options.fetch`: `content-type: application/json` on a request with a body (the v1 API has no CSRF check, as it takes a bearer only; the type tells the JSON body), the grant header when set, JSON parse, an error answer → `FerrobaseError(code, message, undefined, { reason })`, a shape check of each answer (as `admin.ts` `fieldOf`), `204` → `undefined`. Paths are URL-encoded segments.

- [ ] **Step 4: Run, see them pass.** Step 2 command, then `$BR sh -c 'cd client && pnpm install --frozen-lockfile && pnpm exec tsc --noEmit'` (`tests` is in the `include` of `client/tsconfig.json`, so the `@ts-expect-error` lines are checked), and `$BR sh -c 'cd client && pnpm install --frozen-lockfile && pnpm exec vitest run tests/auth-admin.test.ts tests/readme-rules.test.ts'` (the auth helpers and the README rules of the client) — PASS.

- [ ] **Step 5: Checks.** The client has no biome and no lint script (`client/package.json` scripts: `test`, `typecheck`, `test:react-native`): the checks are Step 4's `tsc --noEmit` and `$BR cargo fmt --all --check`.

- [ ] **Step 6: Commit**
```bash
git add client/src/operator.ts client/tests/operator.test.ts client/package.json README.md
git commit -m "client: @ferrobase/client/operator, the typed operator functions"
```

---

### Task 11: An org write of a key that the plan sets is refused

Coordinator ruling (2026-12-23): PR 2 ships the plan override, so the refusal ships with it. Fact: a plan value reaches the org as a supervisor flag (`set_by_supervisor`), and `held_keys` (`crates/ferrobase/src/shard_settings.rs:437`) already holds each key of `set` and of the supervisor env. `ops::settings_set` (`crates/ferrobase-auth/src/ops.rs:2091`) calls `Auth::refuse_held_key` (`service.rs:806`) before its key check, and that refusal is `shard_level_key` (403) with the key name. Ruling: keep that code; a new code (`setting_set_by_deployment`) would name the same case two ways. Cost if wrong: one rename of the code before a client reads it.

**Files:**
- Test: `crates/ferrobase/tests/shard_settings.rs` (next to `:369-384`).
- Modify: only if a test shows a gap (for example, a key of a plan that `held_keys` misses).

- [ ] **Step 1: Write the tests first.** For each of `operator.permissions` and `api.tokenStepUp`:
  - the supervisor sets the key: `settings.set` of that key on the control socket of the org gives `shard_level_key`, and the message names the key;
  - the twin, the supervisor does not set the key: the refusal is not `shard_level_key`. In PR 2 the org has no write of either key, so the refusal is `invalid_request` (`operator.permissions` is never an org write, S2; the app write of `api.tokenStepUp` comes in PR 3, whose twin asserts that the write works).
- [ ] **Step 2: Run.** `$BR cargo test -p ferrobase --test integration -- shard_settings::`. If they pass at once, show RED by a temporary change that removes the key from `held_keys`, and record it in the report. Then put the code back.
- [ ] **Step 3: Checks** of Global Constraints. **Step 4: Commit** `shard: tests that a plan key is held from an org write`.

---

## Self-review notes

- Spec coverage: namespace and log line (Task 6); client (Task 10); groups and `operator.permissions` (Task 1); superuser, `forbidden`, impersonation, token `admin` (Task 6); session step-up, grants, header, reasons, ends, events (Tasks 2, 3, 6); `api.tokenStepUp` (Tasks 1, 3, 6); audit writer and readers (Tasks 2, 4); runs, long-poll, list, visibility, marks, retention (Tasks 5, 7); each read (Tasks 6, 8, 9); shard: reads use the same paths (no refusal added).
- The nine step-up cases of the spec are in Task 3 (auth crate) and the HTTP path of each kind of proof in Task 6.
