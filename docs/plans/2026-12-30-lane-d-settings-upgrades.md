# Lane D: Operator Writes of Settings (G16 PR 3) and Upgrades on a Schedule (G15) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** An app screen writes the settings of the allowlist, the secrets, `requireMfa` and `api.tokenStepUp` through the operator API (a stored source in `_settings`), and the server upgrades its operator packages from npm in a nightly window, with one attempt per window, a way back after a failure, and no retry of a failed set.

**Architecture:** The config crate gets a `stored` layer (below the file, above `package.json`). The binary owns the static allowlist and the section checks (`stored_settings.rs`), reads the stored rows in `serve_settings::layers` on a connection that changes no file, and drops a section's rows at start when its check fails. The auth crate owns the write transaction (actor and groups again, the check, the row, the event), the operator path of the secrets, the MFA write and the live cell of `api.tokenStepUp`. `operator_http` gets one change gate (M11) and the write routes. G15 adds the section `upgrades`, a record table `_operator_upgrades` (data crate), a system path into `Operations` (actor `system`, exact versions with the stored range kept), an attempt state machine over a trait (unit-tested on a `TestClock`), and a scheduler task of `serve`.

**Tech Stack:** Rust (edition 2024), axum, rusqlite, tokio `watch`, `chrono-tz` (workspace dependency, `Cargo.toml:86`, used by `crates/ferrobase/Cargo.toml:244`); TypeScript client (vitest, tsc).

**Spec:** `.superpowers/lane-d/spec.md` (owner-approved 2026-12-30; section 9 overrides sections 1-8). Its full text is quoted below.

**Base:** branch `lane-d-settings-upgrades` = `origin/main` at `661dfb358`. Every `file:line` below is of that commit.

## Spec

> # Lane D spec: operator writes of settings (G16 PR 3) and upgrades on a schedule (G15)
>
> Base: origin/main 661dfb358. PR 2 (operator core, #166) rules apply: namespace `/api/ferrobase/v1/operator/`, the
> checks of `access::checked` before any body byte, groups from `operator.permissions` (never stored), the step-up check
> `Auth::operator_step_up` with grants, bounded refusal events, runs with long-poll, the log line `ferrobase::operator_api`.
>
> ## 1. The stored source
>
> - A written value is a row of the existing auth table `_settings` (`key`, `value` JSON text, `updated_at`,
>   `updated_by`). The key is the full dotted key (each config key has 2+ parts, so it never meets the org setting
>   `requireMfa`). No new table, no new reserved name. Server code cannot read it (a `_` table).
> - Order of the sources, highest first: flag (`--set` too) > supervisor (org of a shard) > process env > `.env` >
>   configuration file > **stored** > `package.json` > default. The deployment always wins over the app; the operator's
>   screen wins over the app's own default (`package.json`).
> - `ferrobase_config::Layers` gets a `stored: BTreeMap<String, Value>` layer and `Source::Stored`. `Layers::raw` reads it
>   after the file and before `package.json`, as `Raw::Json` (the parse of each key is the one of `package.json`, so no
>   second parser). A stored value is read only for a key that is on the allowlist (section 2), also for a
>   `Place::Deployment` key there; any other stored row is ignored.
> - The start reads the stored layer in `serve_settings::layers`, with a read-only open of the database (as
>   `operation::record::operator_rows` does before any write). No database: no stored layer. `config show` then shows
>   the source `database` (no change to its other output).
> - A stored row at start that is not on the allowlist now, names no key now (a package went), or does not parse:
>   ignored, one `error` line `stored_setting_ignored` (key, reason, no value), and GET settings shows it with
>   `stored.ignored: true`. The start goes on with the value below it. Fail-safe: a bad stored value never stops a
>   server that has no shell user. The deployment sources stay the recovery path.
>
> ## 2. The allowlist (static, in the binary)
>
> Each entry: key (or pattern), group, when it applies, and its check (the start's own resolve of that section, run on
> the layers of the start plus the candidate value, so a written value can never stop the next start).
>
> | Keys | Group | Applies | Check |
> |---|---|---|---|
> | `api.tokenStepUp` | `settings:api` | now | `AuthSettings` parse; session step-up only (no grant) |
> | `upgrades.auto`, `upgrades.window`, `upgrades.timeZone` (new, section 6) | `settings:upgrades` | now | upgrades parse |
> | `backup.schedule`, `backup.keep`, `backup.target`, `backup.s3.{bucket,endpoint,region,prefix,pathStyle,accessKeyId}` | `settings:backup` | restart | `BackupSettings::resolve` |
> | `mail.from`, `mail.replyTo`, `mail.transport`, `mail.smtp.{host,port,security,username,pool,timeoutSeconds}` | `settings:mail` | restart | `MailSettings::resolve` (+ the SMTP config check of the start) |
> | each declared non-secret key `pkg.<n>.<k>` of an installed package | `settings:pkg.<n>` | restart | the package settings resolve |
> | secrets `backup.s3.secretAccessKey`, `mail.smtp.password`, each declared secret of an installed package | `secrets:<section>` | as today (`now`, or `restart` for a required secret of a Rust package) | the existing `Secrets` checks |
>
> Never writable: every other key, among them `operator.permissions`, `auth.*`, `http.*`, `tls.*`, `serverCode.*`,
> `storage.*`, `packages.*` (registry and npm tokens: a supply-chain path), `push.*`, each `Level::Shard` key. A later PR
> adds an entry with its group and its check; it never removes one.
>
> ## 3. The API (new routes; group checked before the body: the key is in the path)
>
> - `PUT operator/settings/{key}` body `{value, dryRun?}` (`deny_unknown_fields`). A secret's `value` is a string. Answer
>   `200 {key, source: "database", appliesAt, pending, dryRun}` (no value for a secret; a non-secret echoes `value`).
> - `DELETE operator/settings/{key}?dryRun=true|false` removes the stored value. Answer `200 {key, removed, source,
>   appliesAt, pending, dryRun}` (`source` = the source in use after the remove).
> - `PUT operator/mfa` body `{requireMfa: bool, dryRun?}` (group `mfa`). Answer `200 {requireMfa, dryRun}`.
> - `GET operator/settings` (PR 2) gains per entry: `writable` (true when on the allowlist, held, and no higher source
>   sets it), `lock`: `null` | `"deployment"` (flag, env, `.env`, file: the label "set by the deployment") |
>   `"supervisor"` (org of a shard) | `"notAllowed"` (not on the allowlist), `stored: {value|null, updatedAt, updatedBy,
>   ignored} | null`, `pending` (a restart key whose stored value is not the value in use). `source` gains `database`.
> - Errors: `forbidden` 403 (group); `reauth_required` 403 with `reason` (step-up); `unknown_setting` 404 (no such key);
>   `setting_not_writable` 403 (not on the allowlist); `set_by_deployment` 409 (a flag/env/.env/file value; the message
>   names the key and the source kind, never a value); `shard_level_key` 403 (existing code: supervisor key, Task 11 of
>   PR 2); `package_ops_supervised` 409 (`upgrades.*` in an org of a shard: no scheduler there); `invalid_value` 400
>   (names the key and why, never a secret value); `read_only` 503; `storage` 500.
> - Order of one write: `access::checked` → the key from the path → its group (`settings:`/`secrets:` + section) →
>   `forbidden` before the body → body (≤ 1 MiB; a secret ≤ `MAX_SECRET_BYTES`) → the check of the value → dry run: answer
>   (log line only, no step-up, no event) → else the step-up gate → one write transaction (re-read of the actor's users
>   row and groups in the transaction; a lost group is `forbidden`; the precedence check; the row; the event) → after the
>   commit, the live value of a `now` key.
> - **M11 gate helper:** one `operator_http` function `change_gate(api, route, parts, body, call) -> (caller, proof,
>   bytes)` for every change route: the checks, the body, the group after the body when the body names it, the grant
>   header, `operator_step_up`. A post-body `forbidden` writes the bounded refusal event through one
>   `Auth::operator_refused` (ruling 12 of PR 2). The test change route uses it too.
> - Client `@ferrobase/client/operator`: `setSetting(key, value, {dryRun?})`, `removeSetting(key, {dryRun?})`,
>   `setRequireMfa(on, {dryRun?})`, the new fields of `OperatorSetting`, `SettingLock`, the new error codes; README.
>
> ## 4. Who writes what, and step-up
>
> - A superuser holds each group (PR 2). A role holds what `operator.permissions` gives it (deployment sources only).
>   An impersonation session is `not_allowed`; a package session is refused (PR 2 rules).
> - Every non-dry write needs step-up: a session's own proof (`auth.stepUpMinutes`, TOTP rule), or for an `admin`-scope
>   token of a current superuser a grant of the group (fn `set` or `remove`), or `api.tokenStepUp = off`.
> - `api.tokenStepUp` is `StepUpNeed::SessionOnly`: a token can never change it, with or without a grant, also when it is
>   `off`. Its event is `operator.settings.api_token_step_up {key, old, new}`; it applies at once (the live value in
>   `Auth`, read by `operator_step_up`).
> - A write is refused when a higher source sets the key (`set_by_deployment`, or `shard_level_key` for the supervisor),
>   also a remove. Twin tests: the same write with no higher source works (the PR 2 carry-over items).
> - Secrets: the existing `Secrets` store (sealed, `env > .env > database`) with the operator caller in place of the
>   superuser rule: a role with `secrets:<section>` may set or remove a secret on the allowlist. No answer, event, log
>   line or run holds a value.
> - `requireMfa`: group `mfa`; the existing `mfa.required_changed` event stays, plus `operator.mfa.set {value}`.
>
> ## 5. Events (new kinds; `_auth_events`; readers per group as in PR 2)
>
> `operator.settings.set {key, value, old}`, `operator.settings.removed {key, old}`, `operator.settings.api_token_step_up
> {key, old, new}`, `operator.secrets.set {key}`, `operator.secrets.removed {key}`, `operator.mfa.set {value}`,
> `operator.packages.auto_upgrade {runId, outcome, reason}`. A refused write attempt (`forbidden`) and a refused grant use
> write the bounded refusal event (PR 2 ruling 12). Dry runs and reads write the log line only. `value`/`old` only for a
> non-secret key. The detail projection (`OPERATOR_EVENTS`) gains `key`, `value`, `old`, `new`.
>
> ## 6. G15: upgrades of operator packages on a schedule
>
> - New section `upgrades` (`AppKey::Upgrades`): `upgrades.auto` = `off` (default) | `on`; `upgrades.window` =
>   `HH:MM-HH:MM` (default `03:00-05:00`; the end may be before the start: the window crosses midnight; start = end is
>   refused); `upgrades.timeZone` = an IANA name (default `UTC`; `chrono-tz`, already a workspace dependency);
>   `upgrades.resultJob` = `<package>.<job>` or unset (a job of that package that gets the result; deployment sources and
>   `package.json` only, not on the allowlist). All `Place::Start`, `Level::Org`.
> - The scheduler runs only in `serve` of an app source (not `dev`, `test-server` without a test seam, an org of a shard,
>   or `--prebuilt`; there `upgrades.auto = on` gives one `warn` line at start and nothing runs). It waits on the clock of
>   the instance (`Clock::sleep_until`, so tests move a `TestClock`) for the next window start in the zone, and wakes on a
>   change of a `upgrades.*` value. One attempt per window. A start inside a window whose attempt has not run starts it.
> - **An attempt** is one operator run (group `packages`, fn `auto_upgrade`, actor `system`):
>   1. Candidates: each operator package from npm (`_packages`, origin `operator`, npm source). A dry run of
>      `package.upgrade <name>` for each; `not_an_upgrade` means no new version. No candidate: run `done`, result
>      `{packages: []}`.
>   2. The set key = the sorted `name@newVersion` list. A set recorded `failed`, `refused` or `attempting` is never tried
>      again: the run is `done` with `skipped: "set_failed_before"`. A new version makes a new set.
>   3. A dry run of the whole set with no `allowDataLoss`, no `grants`, no `grantAll`. A refusal (`data_loss_needs_permission`,
>      a needed grant, a peer, any plan code): nothing is applied, the set is `refused`, the run `failed` with that code.
>      The owner does that upgrade by hand.
>   4. The set is recorded `attempting` (so a crash during the operation never retries it), then the real operation
>      with actor `system`; the run links the `package_op` id and waits for its end.
>   5. `done`: the set is `done`. `failed` (before the commit): nothing changed, the old set serves; the set is `failed`,
>      `wayBack: {kind: "notNeeded"}`. `done_with_errors` (after the commit, for example `swap_failed`): the set is
>      `failed`, and the way back runs: a dry run and then a `package.downgrade` of `name@oldVersion` for each upgraded
>      package, with no `allowDataLoss`. Its `done`: `wayBack: {kind: "downgraded", operation}`. A refused or failed
>      downgrade: `wayBack: {kind: "manual", code, preMigrationSet}` (the set id of the `pre-migration` backup of the
>      upgrade when it changed data; a restore needs a stopped server, PR 5). The way back is never tried again by itself.
>   - A transient refusal: the registry does not answer (`registry_unreachable`), or `operation_running`/`seed_running`.
>     Not a failed set. A busy server is tried again when the one-run lock frees or 5 minutes later on the clock, until the
>     window ends; then the run is `failed` `window_closed`. The next window tries again.
> - **The result** (no secret): the run row `result {packages: [{name, from, to}], operation, wayBack, skipped?}` with its
>   `error` code; the auth event `operator.packages.auto_upgrade`; and, when `upgrades.resultJob` is set, that job of
>   that package is enqueued with the payload `{runId, state, code, packages, wayBack}` (the job rules of today: retries,
>   attempts). A job of a package that is not installed: one `warn` line, no enqueue.
> - **Record of sets**: a new private data table `_operator_upgrades (set_key TEXT PK, state CHECK IN ('attempting',
>   'done', 'failed', 'refused'), run TEXT, at INTEGER) STRICT`, beside `_operator_runs`; keeps the newest 1,000 rows.
> - What G15 takes from the later PRs (minimum only): it calls `Operations` (the control-op path of `package.upgrade`
>   and `package.downgrade`) inside the binary with actor `system`. No HTTP package operation route (PR 4) and no
>   restore (PR 5) is added.
>
> ## 7. Security checklist
>
> - Threads and races: each write is one writer transaction (actor and group re-read, precedence, row, event); the live
>   value changes only after the commit; two writes of one key serialize on the writer; a single-use grant is used once
>   (PR 2). The scheduler is one task of the instance (`ferrobase_log::spawn`), holds no lock across `.await`, and takes the
>   one-run lock as any operation; a manual operation and the scheduler cannot overlap.
> - Scope and authority: group before body; group again in the transaction; `operator.permissions` and
>   `upgrades.resultJob` are never stored; the allowlist is static; no write of a `Level::Shard` key; a supervisor key
>   is `shard_level_key`; a deployment key is `set_by_deployment`; `api.tokenStepUp` is session-only; automatic upgrades
>   never add `allowDataLoss` or a grant and only move within the stored npm range.
> - Limits: body ≤ 1 MiB; secret ≤ `MAX_SECRET_BYTES`; key ≤ 256 bytes; refusal events bounded per user; one attempt per
>   window; `_operator_upgrades` ≤ 1,000 rows; runs as PR 2.
> - Durability: stored values and the set record survive a restart; an attempt that a crash cut is never retried
>   (`attempting`); the run is marked `interrupted` at start (PR 2); a stored value that does not parse is ignored, never a
>   stop.
> - Descriptors and temp files: the read-only open of the database at start closes before the writer opens; no new temp
>   file (the operations keep their own).
> - Fail-closed: unknown key, key not on the allowlist, a stored row not on the allowlist → not used; storage error in the
>   group or precedence read → refusal; `api.tokenStepUp` invalid stored → default `required`; `upgrades.auto` default
>   `off`; a scheduler that cannot read its keys does nothing.
>
> ## 8. Decisions that are hard to reverse
>
> 1. The order: stored below the file, above `package.json` (a public rule; a later change flips which value wins).
> 2. `_settings` holds the stored config values with full dotted keys (a data format in each database).
> 3. The allowlist entries and the group of each (a screen depends on them; removing one breaks an app).
> 4. The event kinds and the error codes of section 3 and 5 (clients and readers depend on them).
> 5. The way back after a failed automatic upgrade: an automatic downgrade without data loss, else a manual restore of the
>    named pre-migration set (never an automatic restore, never `allowDataLoss`).
> 6. A set that failed is never retried by itself; the record `_operator_upgrades` keeps it.
>
> ## 9. Changes after the opus security review (they override sections 1-8)
>
> - **C1 endpoint keys.** `mail.transport`, `mail.smtp.{host,port,security,username,pool,timeoutSeconds}`,
>   `backup.target`, `backup.s3.{bucket,endpoint,region,prefix,pathStyle,accessKeyId}` and each `pkg.<n>.*` key are
>   *endpoint keys*. A write of one needs a superuser, or the group `secrets:<section>` as well as `settings:<section>`.
>   It is refused with `set_by_deployment` while any secret of that section (`mail.*`, `backup.*`, `pkg.<n>.*`) comes from a
>   deployment source (env, `.env`). So a role can never send a secret that it cannot write to a host that it chose.
>   A role with only `settings:backup` / `settings:mail` writes `backup.schedule`, `backup.keep`, `mail.from`,
>   `mail.replyTo`.
> - **I1 combined check.** The section check runs inside the write transaction: the start layers, the stored rows read
>   in that transaction, plus the candidate (a DELETE: without the key). At start, when the resolve of a section fails with
>   its stored values, the start drops the stored rows of that section from the layer (not from the table), writes one
>   `error` line `stored_settings_ignored` (section, keys, no value) and resolves again.
> - **I2.** An ignored stored `api.tokenStepUp` gives `required`, whatever the lower layers say. A stored `off` writes the
>   `api_token_step_up_off` warn line at start with source `database`. A stored or `package.json` `upgrades.auto = on`
>   writes one warn line `auto_upgrades_on` (key, source).
> - **I3 shards.** In an org of a shard every `PUT`/`DELETE operator/settings/{key}` is `settings_supervised` (409): the
>   supervisor owns the settings of an org. The stored layer is not read there. `PUT operator/mfa` keeps the existing
>   `ops::settings_set` rules there (`refuse_held_key("requireMfa")`). The scheduler does not run there.
> - **I4 readers of the stored layer.** `serve_settings::layers` reads it for each caller (one function, so a command with
>   no server, such as `backup now`, uses the same values as the server), through `connection::open_unchanged` (writes no
>   file, also for `config show`). No database or no `_settings` table: no stored layer. A database that does not open:
>   no stored layer and one `error` line `stored_settings_unread`. `test-server` starts on a new directory (none).
> - **I5 live values.** `Auth` keeps `api_token_step_up` in a cell (`watch`) set after the commit; `operator_step_up`
>   reads it. The instance has a `watch::Sender<UpgradeSettings>`; the scheduler waits on its receiver.
> - **I6 exact versions.** The dry run of step 3, the real operation of step 4 and the way back use `name@version`
>   exactly. Under the one-run lock, before step 4, the installed versions must equal the `from` of the set, else the run is
>   `failed` `set_changed` (not a failed set). The op row of an automatic operation has the actor `system` (new op actor;
>   `_package_ops.actor = 'system'`).
> - **I7 bounds of a move.** An automatic upgrade never changes the major version (for `0.x`: the minor; for `0.0.x`:
>   the patch) and never picks a pre-release, whatever the stored range. Such a package is left out with `reason: "major"`
>   in the result.
> - **I8 durable window.** Before step 1 an attempt writes the row `window:<window start UTC ms>` (state `done` at the
>   end) in `_operator_upgrades`; a start or a wake skips a window that has that row, also after an off/on toggle. At
>   start, each `attempting` set becomes `failed` with code `interrupted`; its run gets that result, the event and the
>   `resultJob` are written, with `wayBack: {kind: "manual", preMigrationSet}` (from `_package_ops.backup`). A crash of
>   the new set at its own start is not detected (G15 open question 2: only the states of the operation count).
> - **I9 when the way back runs.** Only for `done_with_errors` with the code `swap_failed` (a static list of codes, one
>   entry now). Any other `done_with_errors` (for example a failed platform release): the set is `done`, the run
>   `done_with_errors`, `wayBack: {kind: "notRun", code}`. The way back is one `package.downgrade` with all
>   `name@oldVersion` specs; a busy lock is retried as the transient case.
> - **I10 sizes.** A non-secret value is at most 16 KiB of JSON text (`invalid_value`). In an event, `value` and `old`
>   are cut to 1 KiB of text with `truncated: true`.
> - **I11.** `api.tokenStepUp` is writable only by a superuser in a session (a role with `settings:api` gets `forbidden`).
>   A write of `upgrades.*` needs the group `packages` as well as `settings:upgrades`.
> - **I12 sensitive keys.** `mail.smtp.username`, `mail.smtp.host`, `backup.s3.accessKeyId`, `backup.s3.endpoint` are
>   *sensitive*: their events hold no value (`changed: true`); GET settings shows their value only to a caller who may
>   write them.
> - **Minor fixes.**
>   - Transient: `npm_unreachable` (try again next window). `npm_no_version`, `npm_not_found`: the package is left out with
>     that reason; the others go on.
>   - A busy lock is tried again 5 minutes later on the clock, until the window ends (`try_take` sends no signal).
>   - A shard org reads no process env: `EnvSource::Supervisor` maps to `lock: "supervisor"`.
>   - The operator path of a secret refuses with `set_by_deployment` when env or `.env` sets the key (the CLI keeps
>     today's rule) and writes only `operator.secrets.set` / `operator.secrets.removed` (not `secret.set`). A list secret
>     (repeat key) is not on the allowlist.
>   - An uninstall of package `n` deletes the stored rows `pkg.<n>.*` in its commit.
>   - `_operator_upgrades`: `done` and `window:` rows keep the newest 1,000; `failed`, `refused`, `attempting` rows are
>     deleted only after 365 days. The `attempting` row commits before the operation starts (so before its pre-migration
>     backup, which then holds it).
>   - DST: a window start in a gap moves to the first valid minute after it; a repeated local time uses its first instance.
>   - A body that does not parse gets a fixed message (no serde text). An unknown query parameter is `invalid_request`.
>     The path key is one segment (axum decodes it), at most 256 bytes, no `/`.
>   - `PUT operator/mfa` uses `ops::settings_set` (with `refuse_held_key`).
>   - `OPERATOR_EVENTS` gets one entry per new kind with its fields; `old` is the value in use before the write.
>   - Outcomes:
>
> | Case | Run state | Set state | Event outcome |
> |---|---|---|---|
> | no candidate | done | – | ok |
> | set failed before | done (`skipped`) | unchanged | ok |
> | plan refused | failed (plan code) | refused | failed |
> | transient (`npm_unreachable`, busy until window end) | failed (`npm_unreachable` / `window_closed`) | – | failed |
> | `set_changed` | failed | – | failed |
> | op done | done | done | ok |
> | op failed before commit | failed (op code) | failed | failed (`wayBack: notNeeded`) |
> | `swap_failed`, downgrade done | done_with_errors | failed | failed (`wayBack: downgraded`) |
> | `swap_failed`, downgrade refused/failed | failed | failed | failed (`wayBack: manual`) |
> | other done_with_errors | done_with_errors | done | ok (`wayBack: notRun`) |
> | interrupted (start) | interrupted | failed | failed (`wayBack: manual`) |

## What TinyCld gets (lane brief scope item 2)

TinyCld's setup wizard asks about automatic updates, and three settings tasks need a write (`inputs/lane-d/tinycld-g15.md`, `tinycld-g16.md`). This plan gives them one call each, from a signed-in session after `auth.reauth`:
- `operator.setSetting('upgrades.auto', 'on')`, `setSetting('upgrades.window', '02:00-04:00')`, `setSetting('upgrades.timeZone', 'Europe/Berlin')` (a superuser, or a role with `settings:upgrades` and `packages`); `applies: now`.
- `operator.settings()` gives each key with `value`, `source`, `writable` and `lock` (`"deployment"` is the label "set by the deployment"); a secret shows only `set` and its source (G16 "Wanted behavior").
- `setSetting(key, value, { dryRun: true })` checks a value with no step-up and no write; `removeSetting(key)` puts the value below back.
- The result of each nightly attempt is the run (`operator.runs({ group: 'packages' })`), the auth event `operator.packages.auto_upgrade`, and the job that `upgrades.resultJob` names (G15 "an event that server code can read").

## Facts (checked on 661dfb358)

Config crate:
- `Source` (`crates/ferrobase-config/src/layers.rs:36-49`: `Flag`, `Supervisor`, `Env(_, Process|Supervisor|File)`, `File`, `Package`, `Default`), `describe` (`:54-65`), `Layers` (`:70-87`, `Default`; built with `..Layers::default()` in `crates/ferrobase-config/tests/layers.rs`, and by a full struct literal only at `crates/ferrobase/src/serve_settings.rs:562-570`; `shard_settings.rs:322-358` and every other literal use `..Layers::default()`). `Layers::raw` (`:312-339`): flag, then one `env.get` (the process env or the env file of the supervisor, then `.env`), then the file, then `return None` for `Place::Deployment` (`:335-337`), then `package.json` as `Raw::Json`. A secret key gives `None` (`:314-316`).
- Matches on `Source` outside the crate: `crates/ferrobase/src/config_view.rs:48-58` (`SourceKind::of`), `crates/ferrobase/src/shard_settings.rs:500-504` (`refuse_private_targets`), `crates/ferrobase-auth/src/settings.rs:367` (the `api_token_step_up_off` warn for `Source::Package`).
- `AppKey` (`crates/ferrobase-config/src/app_keys.rs:14-44`, `ALL: [AppKey; 14]` `:52-67`): no `Upgrades` yet.

The serve keys and their parse:
- `serve_settings::one_text` refuses `Raw::Json` for each scalar (`crates/ferrobase/src/serve_settings.rs:372-378`); `scalar`, `whole`, `boolean` go through it (`:382-411`). `BackupSettings::resolve` (`backup_settings.rs:95`) and `MailSettings::resolve` (`mail_settings.rs:161`) read with them. **So a stored scalar given as `Raw::Json` fails every backup and mail key** (ruling 2).
- `backup.*`, `mail.*` are `Place::Deployment` (`crates/ferrobase/tests/fixtures/keys.txt`; `backup.dir` is `Level::Shard`), `api.tokenStepUp` and `operator.permissions` are `Start Org` (`keys.txt:1`, `:124`). Column 6 is computed: `dev` = in `dev_registry`, `ignored` = a `SERVE_KEY_GROUPS` key that `dev` does not read (`serve_settings.rs:150-158`, `ignore_env_of`). The router reads `keys.txt` too (`ferrobase-router/src/keys.rs:8`, `ferrobase-router/tests/settings.rs:36`).
- `serve_settings::layers` (`:543-571`) is the one reader of the layers: 19 callers (`lib.rs:402`, `lib.rs:1565`, `config_command.rs:467`, `backup_command.rs:229,284`, `operation/steps.rs:229`, `dev/session.rs:1601`, `test_server.rs:519`, `seed_*`, `migrate.rs:678`, …). An org of a shard brings its own layers (`lib.rs:1563-1566` takes `settings.layers`; `shard_settings::org_start`, `instance.rs:288`).
- `serve_settings::read` (`:211-259`) resolves mail and backup; `lib.rs:1578-1580` runs `backup.start_key(env)` (an S3 target with a schedule and no key stops the start), `lib.rs:1596-1598` runs `mail.smtp_config(public_host)` for SMTP; `resolve_package_settings` (`package_settings.rs:34`) adds the package keys to the registry after the app loads (`lib.rs:1650-1655`).
- `operation::record::operator_rows_unchanged` (`operation/record.rs:62-73`) is the model of a read with `connection::open_unchanged` (`crates/ferrobase-data/src/connection.rs:69`); `database_file` (`operation/record.rs:15`, a private `fn`), `has_table` (`operation/record.rs:36`, `pub(crate)`). `BackupSettings::resolve`/`MailSettings::resolve` callers with a stored layer: `serve_settings.rs:245,248`, `backup_command.rs:231,275`, `config_command.rs:516,519`, `seed_command.rs:172` (`shard_settings.rs:419,422` has no stored layer).
- `config show` prints `source.describe(key)` (`config_command.rs:865,881`).

Auth crate:
- `_settings` (`crates/ferrobase-auth/src/schema.rs:134-136`, in `PRIVATE_TABLES` `:37`) holds `requireMfa` (a one-part key). `OrgSettings::set` writes `updated_by = NULL` (`settings.rs:1083-1091`). `ops::settings_set` (`ops.rs:2235-2252`): `no_package`, `refuse_held_key`, only `requireMfa`, event `mfa.required_changed`.
- `Auth.settings: Arc<AuthSettings>` (`service.rs:305`); `operator_step_up` reads `self.settings.api_token_step_up` (`operator_grants.rs:684`). `AuthSettings::load` (`settings.rs:358`) warns `api_token_step_up_off` only for `Source::Package` (`:367-374`).
- `Auth::operator_refused(actor, kind, group, fn, source)` (`operator_grants.rs:293-317`) writes the bounded `forbidden` event; `record_operator_in` (`operator.rs:312`), `OPERATOR_EVENTS` (`operator.rs:241-245`, three grant kinds), `BASE_KEYS` (`:236`). `EVENTS` (`events.rs:10`); `whole::events_table_is_the_spec` (`tests/whole.rs:819-835`) leaves the operator kinds out of the scripted run.
- `actor_in(tx, actor, now)` (`manage.rs:156`, `pub(crate)`) reads the actor again in a transaction. `Auth::refuse_held_key` (`service.rs:839-852`).
- Secrets: `MAX_SECRET_BYTES = 65_536` (`config_secrets.rs:30`); `Secrets::set` (`:233-283`) and `remove` (`:293-323`) check `superuser_only` (`:578-585`) before and in the write, call `refuse_held_key`, write `secret.set`/`secret.removed`, bump `generation`; the env value wins (`SecretView.hidden_by`). `SecretView.restart_needed` (`:57-79`).

Binary, operator API:
- `operator_http::routes` (`operator_http/mod.rs:116-136`; route `mfa` is `get(mfa_read).fallback(other_method_get)`); `OpRoute`/`Need`/`GroupNeed`/`impl OpRoute` (`:140-244`); `answer` (`:341-371`) runs `access::checked` for every route, then gives the `OperatorCaller` to the handler. `grants::create` (`grants.rs:51-75`) reads the body and has its step-up in auth (session only, no grant header). `access::checked` (`access.rs:46-74`) and `authorized` (`:97-136`, a pre-body `forbidden` writes `operator_refused` through `refused_change` `:141-152` only when `Need.event` is set). The test change (`test_routes.rs:143-180`) checks the group after the body by hand and writes no event.
- `GET settings` (`settings_read.rs:14-64`): `writable: false`, `appliesAt: "restart"` for each non-secret. `ConfigSnapshot {layers, registry, data, auth, packages}` (`config_view.rs:15-23`); `SourceKind` has `Database` already (`:41-42`).
- Instance wiring: `OperatorService::new(..).with_board(..).with_data_dir(..).with_config(config)` (`instance.rs:596-604`); `mark_at_start` (`instance.rs:379-380`, `operator_http/runs.rs:159-177`); the data clock (`files_clock`, `instance.rs:488-491`: `SystemClock`, or the harness clock of `test-server`). `RunBoard::new()` is made at `instance.rs:381`, after `mark_at_start`. `OperatorService` (`mod.rs:55-64`) has no `Operations` handle; the instance holds `operations: Option<Arc<Operations>>` (`instance.rs:121`; `None` under the harness, `lib.rs:2200`). `dev` builds `OperatorService::new(..)` with no config (`dev/session.rs:2083`). `config_view.rs:81` destructures `ConfigSnapshot` with every field; its one literal is `lib.rs:1660`.

Binary, operations:
- `Operations::run(actor, op, args)` (`operation/live.rs:543-582`) maps each non-CLI actor to `Actor::Cli` (`:577-580`) and calls the private `start` (`:677-767`), which takes the one-run lock with no wait (`:721`, `OneRun::try_take` `server_ops.rs:126-149`: `operation_running`/`seed_running`), answers a dry run `{operation: null, plan, state}`, a refusal `{refused: {code, message, details}}` (`fn refusal` `:509`), else `{operation, plan, state}` and spawns the task. `ends` (field `:103`, made `:534`) counts each end.
- `operation::request::Actor` (`request.rs:138-161`): `Cli`, `CliPeer`, `Start`, `Sighup`; `_package_ops.actor` is `TEXT NOT NULL` with no `CHECK` (`crates/ferrobase-data/src/package_ops.rs:13-19`).
- `upgrade name@<req>`: the request is `Request::parse_optional(text)` (`operation/npm.rs:123-125`), and the plan stores the range as written (`stored_range` `:140-145`, `:178-181`); a downgrade stores `=<version>` (`exact_request` `:80-87`). **So an upgrade to `name@1.2.3` pins the stored range** (ruling 17).
- `swap_failed` is `done_with_errors` (`live.rs:1318-1325`); the fault `swap-panic-early` (`operation/fault.rs:45-47,81`) reads `FERROBASE_TEST_OP_FAULT` at each check (`:95-97`), so it hits a later downgrade too.
- Registry errors are `npm_fetch_failed` (`crates/ferrobase-packages/src/npm/registry.rs:388-553`); no product code says `npm_unreachable` or `registry_unreachable` (`npm_unreachable` is only a stub of `operation/npm.rs:478-482`). `npm_not_found` (`registry.rs:439`), `npm_no_version` (`solve.rs:310`, `deps.rs:546`), `not_an_upgrade` (`plan.rs:240`).
- `step_error(code, step, message)` (`operation/steps.rs:58-60`). The uninstall deletes `_secrets` of `pkg.<n>.` with `secret_range` in its transaction (`crates/ferrobase-data/src/uninstall.rs:117-119,274-276`).
- Jobs: `Database::enqueue_job(origin, NewJob {package, name, payload, key, delay_ms}, None)` (`database.rs:8281`, `jobs.rs:56-67`, `MAX_JOB_PAYLOAD`); the cron path is the model (`crates/ferrobase-data/src/cron.rs:172-190`, `enqueue_run`). `NewRun` has a `links: RunLinks` field too (`operator_runs.rs:137-150`). `interrupt_runs_on` is `crates/ferrobase-data/src/operator_runs.rs:468-500`. `Clock::sleep_until` and `TestClock` (`database.rs:211-223`, `:248-…`). Runs: `RunBoard::begin`/`change` (`operator_http/runs.rs:81,99`), `RunCredential::System` exists (PR 2).
- Fixtures: `FakeRegistry` (`ferrobase_packages::npm::fake`), the `ops` app fixture and its use in `crates/ferrobase/tests/npm_live.rs:1-…`; PR 2 shard tests `shard_settings.rs:408-443`.

Client: `client/src/operator.ts` (329 lines; `OperatorSetting` `:105-114`, `Operator` `:154-…`, `createOperator` `:234`); tests `client/tests/operator.test.ts`, server helper `startAuthServer` (`client/tests/auth-server.ts:201`; it reads `CARGO_TARGET_DIR`, `:15-18`). README "Operator functions for an app" (`README.md:1692-1797`), "Configuration" (`:332`), "Packages: operations" (`:1854`).

## Rulings (what — why — cost if wrong)

1. **Modules.** Config: `Layers.stored`, `Source::Stored`. Binary: `stored_settings.rs` (allowlist, read, section checks, start fallback), `upgrade_settings.rs` (keys, parse, windows), `operator_http/gate.rs` (M11), `operator_http/settings_write.rs` (PUT/DELETE settings, PUT mfa), `upgrades/{mod.rs, attempt.rs, ops.rs}` (scheduler, state machine, real ops). Auth: `operator_settings.rs` (write transaction, event writer of the new kinds, MFA write, the live cell). Data: `operator_upgrades.rs`. — spec 1-6 — a move is a rename.
2. **A stored scalar is a text.** `serve_settings::layers` gives each stored JSON string as `Raw::Texts([s])`, a number or a bool as `Raw::Texts([json text])`, an array or an object as `Raw::Json`. — `one_text` refuses `Raw::Json` for each serve key (fact), and the spec's aim is "no second parser": the env parse is that one parser. The `_settings.value` format stays JSON text (decision 2 unchanged). — a key whose `package.json` parse differs from its env parse reads a stored value as the env parse does.
3. **Org setting rows are not config rows.** A `_settings` key with no `.` (`requireMfa`) is skipped with no log line. — every config key has 2+ parts (spec 1); else each start logs `stored_setting_ignored` for `requireMfa`. — none.
4. **Two steps of the allowlist filter.** `serve_settings::layers` keeps the rows of the core entries and the rows of the form `pkg.<name>.<key>`; `lib.rs::start`, after `resolve_package_settings` (`lib.rs:1650-1655`), drops a `pkg.` row whose key the registry does not declare or declares as a secret (one `error` line `stored_setting_ignored`, reason `unknown_key`). — the package keys are in the registry only after the app loads. — a command with no app (`backup now`) reads a `pkg.` row that names a removed key; it reads no package key, so nothing uses it.
5. **The section check** of an entry is every check of the start that can stop it for that section: `api` → the parse of `api.tokenStepUp` alone (the `TokenStepUp` text parse of `AuthSettings`; not the whole `AuthSettings::load`, which writes the start's warn lines again at each write; preflight); `upgrades` → `UpgradeSettings::resolve`; `backup` → `BackupSettings::resolve` and `start_key(env)`; `mail` → `MailSettings::resolve` and, for `smtp`, `smtp_config(public host)`; `pkg.<n>` → `resolve_package_settings` (it reads only `app.packages`: give it `&[Package]`, so the write transaction can run it on `ConfigSnapshot.packages`; preflight). One function `stored_settings::check_section` serves the write transaction (I1) and the start fallback. — spec 2 "a written value can never stop the next start"; `start_key` and `smtp_config` stop a start (fact) — none.
6. **M11 as one gate with two phases.** `gate::open(api, checked, route, parts, body, group, logged) -> Result<Gated, Refusal>` takes the `OperatorCaller` that `answer` got from `access::checked` (`answer` runs it for every route, `mod.rs:350`; the gate never runs it a second time; preflight), then runs the exact group need, the post-body group (when the body names it, writing the bounded event through `Auth::operator_refused`), and reads the body; `Gated::step_up(call) -> Result<(OperatorCaller, StepUpProof), Refusal>` reads the grant header and runs `operator_step_up`. — spec 3 orders "the check of the value → dry run → else the step-up gate" between the body and the step-up, so one call that returns the proof cannot skip step-up for a dry run. — two calls in place of one.
7. **Pre-body need of a write.** The routes have `GroupNeed::Any` in `access::checked`; then the gate checks the exact need of the key from the path (ruling 8) before the body. — the group depends on the path key; `GroupNeed` is static per route. — none.
8. **Order of the refusals of a write** (after `access::checked`): in an org of a shard → 409 `settings_supervised` (I3; also for `upgrades.*`, so `package_ops_supervised` never answers on a settings route); the path key > 256 bytes or with `/` → 400 `invalid_request`; no such key in the start registry → 404 `unknown_setting`; not on the allowlist (also a repeat key and `upgrades.resultJob`) → 403 `setting_not_writable`; the need (ruling 9) not held → 403 `forbidden` with the bounded event; then the body. — spec 3 order; I3 overrides section 3. — none.
9. **The need of an entry.** `api.tokenStepUp`: a superuser in a session (else `forbidden`; a token: `reauth_required` `session_only`); `upgrades.*`: `settings:upgrades` and `packages`; an endpoint key (C1): a superuser, or `settings:<s>` and `secrets:<s>`; a secret: `secrets:<s>`; another key: `settings:<s>`. The call group of the step-up (and of a grant) is the first group of that list (`settings:<s>`, `secrets:<s>` or `mfa`); `fn` is `set` or `remove`. — spec 4, C1, I11 — a token script needs a grant of `settings:<s>` for an endpoint key, not of `secrets:<s>`.
10. **The write transaction is in the auth crate.** `Auth::operator_setting_write(caller, actor, SettingWrite, check, source)` runs in one `system_write_as`: `actor_in` (a gone session or token: its 401), the need again (`forbidden`, with the bounded event in its own write after the rollback), the rows of `_settings` read in the transaction, `check(rows_after)` from the binary (precedence, C1, the section check; it gives the value in use before the write), the row (`updated_by` = the user id), the event. — the auth crate owns `_settings`, `actor_in` and the events; the binary owns the section checks. — none.
11. **Event values.** `value`, `old`, `new` are JSON values; a value whose JSON text is longer than 1,024 bytes becomes the first 1,024 bytes of that text (at a char edge) as a string, and the detail gets `truncated: true`. A sensitive key (I12) has `changed: true` and no `value`/`old`. `operator.settings.api_token_step_up` replaces `operator.settings.set` for that key. Kind family `settings`/`secrets`/`mfa`/`packages`; `group` is the call group. — spec 5, I10, I12 — none.
12. **The live `api.tokenStepUp`.** `Auth` gets `token_step_up: watch::Sender<TokenStepUp>` from `settings.api_token_step_up` at open; `operator_step_up` reads `*token_step_up.borrow()` (in place of `operator_grants.rs:684`); the binary sends the new value after the commit. A failed start check of the stored value (I2) puts `required` in the layer in place of the row (not a drop), so a lower `off` does not apply. — I2, I5 — a stored bad value hides a `package.json` `off` until the row is fixed or removed.
13. **The operator path of a secret.** `Secrets::operator_set(auth, actor, key, value, need, source)` and `operator_remove(..)`: the key must be on the allowlist (not a repeat key); an env or `.env` value of the key → 409 `set_by_deployment` (before the write and again in it); the need checked in the transaction in place of `superuser_only`; events `operator.secrets.set`/`removed {key}` only; the same seal, row, `refuse_held_key` and `generation` bump. The CLI path is not changed. — spec 4, minor fixes — none.
14. **`PUT operator/mfa`.** `ops::settings_set` keeps its rules through a shared inner function that also takes the need `mfa` (checked in the transaction) and writes `operator.mfa.set {value}` beside `mfa.required_changed`. Dry run: `{requireMfa, dryRun: true}`, no write. — spec 3, minor fixes — none.
15. **The shard org.** `OperatorService::with_supervised(true)` from the instance embedding (`Embedding::Supervised`, `instance.rs:265`); the write routes answer `settings_supervised` first. `PUT mfa` keeps `refuse_held_key` (`shard_level_key`). — I3 — none.
16. **`GET settings` fields.** `value` of a `now` key is the live value (the snapshot layers with the live stored rows); of a `restart` key, the start value. `pending`: a restart key whose value from the snapshot layers with the live rows differs from the start value; a restart secret whose stored `updatedAt` is after the start (`ConfigSnapshot.started_at`, new). `lock`: `supervisor` for `Source::Supervisor`/`Env(_, Supervisor)`, `deployment` for a flag, env, `.env` or file value **and** for an endpoint key while a secret of its section comes from env or `.env` (C1), `notAllowed` off the allowlist, else `null`. `writable` = on the allowlist, need held, lock `null`, not a shard org. A sensitive key shows `value: null` to a caller who may not write it. `stored` from the live rows (`ignored` for a row that the start dropped). — spec 3, C1, I12; a secret value cannot be compared — a restart secret written two times before a restart shows `pending` also when the second write put the old value back.
17. **An exact version keeps the stored range.** `OpRequest` gets `keep_range: bool` (no control-op argument, no CLI flag): the system path sends `name@=<version>` and, with `keep_range`, the plan's `range` of an asked package is the row's stored range (`range_of(row)`, kept on `Asked` by `classify`, `npm.rs:120-132`), not the text of the request. The way back (`package.downgrade name@<old>`) also sends `keep_range`, else `exact_request` stores `=<old>` and pins the package against every later automatic upgrade (preflight). — I6 asks for exact versions, and the checklist says "only move within the stored npm range"; the code would store `=<version>` and stop every later automatic upgrade (fact). — none for the public paths.
18. **`set_changed`.** `OpRequest` gets `expect_from: BTreeMap<String, String>`: right after `try_take` (`live.rs:721`), each named row's version must equal it, else the refusal `set_changed` (no row begun). — I6 — none.
19. **Op actor `system`.** `operation::request::Actor::System`, text `system`. No DDL change: `_package_ops.actor` has no `CHECK` (fact). — I6 — none.
20. **The transient registry code.** The class "the registry does not answer" is the op code `npm_fetch_failed` (the server's only fetch code); the run's `error` is `npm_unreachable`, as the outcome table says. `registry_unreachable` of spec 6 is no code of the server and is not used. — fact; section 9 overrides section 6 — a refusal for a non-public registry address is also retried at each window (one attempt per window).
21. **The state machine is generic.** `attempt::attempt(ctx: &AttemptContext, ops: &dyn UpgradeOps, window: (i64, i64)) -> Option<AttemptEnd>` (`None`: the window has its `window:` row, no run is begun), with `trait UpgradeOps` (ruling list in Task 12); the real `OperationsOps` (Task 11) wraps `Operations`. — the outcome table and the busy retry need a `TestClock` and faults that a process test cannot give cheaply. — the real wrapper has fewer tests (Task 13 covers four paths).
22. **Start marking of an attempt.** In `Instance::open_in`, before `mark_at_start` (`instance.rs:379-380`): each `attempting` set becomes `failed`; its run ends `interrupted` with the result of I8, the event and the result job. A `window:` row left `attempting` becomes `done` (that window was used). `RunBoard::new()` moves before this step (it is made at `instance.rs:381` today); a `ReadOnly` write error is one `warn` line and the start goes on, as `operator_http::mark_at_start` does. — else PR 2's marking copies the op's mark into the run (`interrupt_runs_on`, `crates/ferrobase-data/src/operator_runs.rs:482-486`), and a window row would be taken as a set. — a set whose op ended `done` just before a crash is still `failed` (spec I8, fail-safe).
23. **Test seams** (`test-support` only): `POST operator/_test/auto-upgrade {windowStart, windowEnd}` runs one attempt now as the system; the fault `swap-panic-early-upgrade` hits only an operation of kind `upgrade`. — the scheduler waits on the system clock in `serve`, and the env fault hits the downgrade too (fact). — none in a product build.
24. **The clock of the scheduler** is the data clock of the instance (`files_clock`); `test-server` has no scheduler. — spec 6 — none.
25. **The result job.** `Database::enqueue_job` with a system origin, `NewJob {package, name, payload, key: Some("auto_upgrade:<runId>"), delay_ms: 0}`; a package that is not in the live set → one `warn` line `auto_upgrade_job_skipped`, no enqueue; an enqueue error → one `warn` line (the run stands). — spec 6 — none.
26. **`_operator_upgrades`.** DDL of spec 6 at each open beside `_operator_runs`; the trim runs at each write of a row (as the runs, PR 2 ruling 16): `done` and `window:` rows past the newest 1,000 by `at`, `failed`/`refused`/`attempting` rows older than 365 days. — spec — none.
27. **`dev`.** `dev` reads the four `upgrades.*` keys (`upgrade_settings::KEYS` in `DEV_KEY_GROUPS` too; `keys.txt` column 6 `dev`) only to write the warn line `auto_upgrades_not_here` (spec 6: "there `upgrades.auto = on` gives one `warn` line"); it runs no scheduler and has no write routes. `dev` reads the stored layer (I4 "each caller"); its allowlist keys are `api.tokenStepUp` and `upgrades.*`. — spec 6 needs the warn in `dev`, and a key that `dev`'s registry lacks gives `raw` = `None` there (preflight: the earlier text made the keys `ignored`, which contradicted the Task 13 test) — none.
28. **Carried PR 2 items.** Step-up twin: a superuser session writes `api.tokenStepUp` (works) and a superuser token with a `settings:api` grant gets `session_only` (Task 8). Precedence refusal: a flag, an env, a `.env` and a file value each refuse `set_by_deployment`, and the twin with no such source writes (Task 8). Label: `lock: "deployment"` (Task 10). M11: ruling 6 (Task 7). In a shard, I3 makes the HTTP write `settings_supervised`, so the PR 2 shard twin (`invalid_request` on the control op) stays as it is and no "org write works" twin exists in a shard. — owner-approved I3 — none.
29. **`Source::Stored` text.** `describe` gives `the database`; `config show --json` has `"source": "the database"`. — spec 1 — a script that parses the text.
30. **Where the start fallback runs, and its carrier** (preflight). `Layers` gets `pub stored_ignored: BTreeMap<String, String>` (key → reason; its `Debug` shows keys only) beside `stored` (Task 1). `serve_settings::layers` puts the per-key refusals there (`off_allowlist`, `not_json`) and replaces a stored `api.tokenStepUp` that does not parse with `required` (ruling 12; a key-local parse, so each of the 19 callers that loads `AuthSettings` gets it). The section fallback `stored_settings::fall_back` of `backup`, `mail` and `upgrades` runs before each resolve of that section from a stored layer: `serve_settings::read` (before `:245`), `backup_command.rs:231,275`, `config_command.rs:516-519`, `seed_command.rs:172`; the `pkg.<n>` fallback runs in `lib.rs::start` after `resolve_package_settings`. `CheckContext.public_host` is an `Option<&str>`: `serve_settings::read` has no public host yet (auth loads later), so it runs the `mail` check without `smtp_config`; `lib.rs::start` runs the `mail` fallback again with the host just before `smtp_config` (`lib.rs:1596-1598`) and resolves `settings.mail` again when it drops rows. The write path always gives the host (`ConfigSnapshot.auth.public_url`). Each adds to `layers.stored_ignored`; `ConfigSnapshot` reads it from its `layers` (no second field). — spec I1, I4 ("one function … the same values as the server") — a command that resolves a section and is not in the list would stop on a bad row; the list is all the resolve callers of the fact list.
31. **The static parts of the write routes** (preflight). `Need.event` (pre-body `forbidden` of `access::checked`, `GroupNeed::Any`): `SettingsSet` → `operator.settings.set`, `SettingsRemove` → `operator.settings.removed`, `MfaSet` → `operator.mfa.set` (a caller with no group at all is refused there before the key is read, so its row has the route's kind also for a secret key; the gate's `Before` refusal uses the kind of the key: `operator.secrets.set`/`removed` for a secret). Route `mfa` becomes `get(mfa_read).put(mfa_set)` with a fallback whose `Allow` is `GET, HEAD, PUT`; `settings/{key}` has `put` and `delete` and `Allow: PUT, DELETE`. The log route names `mfa.set`, `settings.set`, `settings.remove` go in the README list of the log line (the `readme` tests). — `Need` is static per route (fact) — none.
32. **`stored` of a secret in `GET settings`** (preflight). A secret's stored value is in `_secrets`, not `_settings`: `stored` is `{value: null, updatedAt, updatedBy, ignored: false}` when the `SecretView` source is `Database`, else `null`. — spec 3 `stored: {value|null, …}` — none.
33. **M11 and `POST grants`** (preflight). `grants::create` keeps its own path: it has no grant header and no `operator_step_up` (its session-only check is in `Auth::operator_grant_create`). Every route that reads a grant header and runs `operator_step_up` (the test change, `PUT mfa`, `PUT`/`DELETE settings/{key}`) uses the gate. — spec M11's aim is one path for the step-up check; `grants::create` has none — a later change of the grant route uses `gate::open` without `step_up`.
34. **Transient answers inside an attempt** (preflight). Each `UpgradeOps` call (the dry runs too, which take the one-run lock) that gives `operation_running` or `seed_running` is tried again after `BUSY_RETRY_MS` on the clock until the window ends (`window_closed`). A transient end after the `attempting` set row is written (`operation_running`, `seed_running`, `set_changed`, `npm_fetch_failed` from `run_set`) deletes that row (`Database::upgrade_remove`, Task 6), so the set is not a failed set. — spec 6 "not a failed set", I6 — a crash between the row and its removal leaves a set `failed` (fail-safe).
35. **The warn lines of the start only** (preflight). `auto_upgrades_on` is written by `serve_settings::read` (and the `dev` start), not by `UpgradeSettings::resolve`, which the write path calls again for each `upgrades.*` write. — I2 "at start" — none.

### Owner items

None. No fact of the code forces a change of the six decisions of spec section 8.

## Global Constraints

- TDD: each task starts with a test that fails on an assertion (stub bodies that return a wrong value, never `todo!()`), then the code, then the test passes. Show the red output in the task report.
- No sleeps or time bounds in tests except `HANG_GUARD` (a failure path only). Scheduler tests move a `TestClock` and wait on a gauge or a log line. No fixed ports (`--port 0`). No real network (`FakeRegistry`). Tempdirs 0700 (`ferrobase_testlog::private_tempdir()`). No `unwrap`/`expect`/`unreachable` on production paths. Never build SQL text from a variable (lists through `json_each(?n)`; key ranges as bound values). No new process-wide state (the `watch` cells are fields of `Auth` and of the instance; tests never call `std::env::set_var`). Spawn only with `ferrobase_log::spawn`, `ferrobase_log::spawn_blocking`, `ferrobase_spawn::spawn_thread`. No `unsafe`. No change to a vendored crate.
- Tests that list keys, groups, routes, files or events compare sets, not counts.
- Each commit compiles; stage named paths only (`git add <paths>`); no `git stash`; no mention of AI in commits.
- Mac only. `$E` below is exactly: `env CARGO_HOME=$HOME/code/vendor/cargo CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only RUSTC_WRAPPER=sccache SCCACHE_DIR=/Volumes/builds/cargo/sccache SCCACHE_CACHE_SIZE=300G CARGO_TARGET_DIR=/Volumes/builds/cargo/ferrobase-lane-d/target FERROBASE_HERMESC=/Volumes/builds/cargo/hermesc/hermesc FERROBASE_REQUIRE_HERMESC=1`. Run each command from `/Users/nas/code/ferrobase-lane-d`, in the foreground (timeout 600000), never in the background; split a command that can pass 10 minutes. If `/Volumes/builds` is not mounted, stop and report. `target/hermesc` is a link to `/Volumes/builds/cargo/hermesc` (present).
- The `ferrobase` integration crate runs with nextest: `$E cargo nextest run -p ferrobase --test integration -E '<filter>'`, the filter `test(/^<module>::/)` or `test(=<module>::<name>)`. Other crates: `$E cargo test -p <crate> --test integration -- <module>::`. A new test file is a `mod` of the crate's `tests/main.rs`, in name order.
- Per task locally: the task's own tests (red, then green), the named neighbour modules, `$E cargo fmt --all --check`, one `$E cargo clippy -p <changed crates> --all-targets -- -D warnings`, and `$E cargo clippy --workspace --lib --bins -- -D warnings` (a `test-support`-only reader makes dead code there). A task that changes a shared type (`Layers`, `Source`, `AppKey`, `OpRequest`, `Actor`, `Auth`, `EVENTS`, `keys.txt`, `OperatorService`) also runs `$E cargo clippy --workspace --all-targets -- -D warnings`. Rustdoc: `$E env RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps --document-private-items` (name a private item in plain backticks, never as an intra-doc link). CI runs everything else.
- Client: `source ~/.nvm/nvm.sh && nvm use 26 && $E cargo build --release -p ferrobase && $E cargo build --release -p ferrobase --features test-support --bin ferrobase-test && cd client && pnpm install --frozen-lockfile && CARGO_TARGET_DIR=/Volumes/builds/cargo/ferrobase-lane-d/target pnpm exec vitest run <files>`; `pnpm exec tsc --noEmit`. Never `npx`.
- Docs in ASD-STE100 style. The README changes in the task that changes the behaviour; all write-ups go in `README.md` (the operator section, "Configuration", "Packages: operations"). No new top-level doc file.
- End of the lane (not per task): one full suite alone, `$E cargo nextest run --workspace` and the client vitest.

## Review Focus

1. A role with `settings:mail` only writes `mail.smtp.host` while `FERROBASE_MAIL_SMTP_PASSWORD` is set: 403 `forbidden` (no `secrets:mail`); a superuser gets 409 `set_by_deployment` (C1); a role with both groups and no env secret writes it (Task 8, `an_endpoint_key_needs_the_secret_group_and_no_env_secret`).
2. Two writes of one key at the same time with different values: both commit in one order, the second event's `old` is the first value, and the live value of a `now` key is the last commit (Task 8, `two_writes_of_one_key_serialize`).
3. A stored `mail.smtp.port = 0` (a row written by a test with no check) and a restart: the start goes on, one `error` line `stored_settings_ignored` names `mail` and the key, the value in use is the one below (Task 3, `a_bad_stored_section_is_dropped_at_start`).
4. A crash during an automatic upgrade (kill after the commit): the next start marks the set `failed` `interrupted`, the run `interrupted` with `wayBack.kind = "manual"` and its `preMigrationSet`, and the next window skips the set (Task 13, `a_crash_in_an_attempt_is_never_retried`).
5. An automatic upgrade when the stored range is `*` and npm has 2.0.0 over the installed 1.0.0: the package is left out with `reason: "major"` and nothing moves (Task 12 `a_major_move_is_left_out`). With the stored range `^1` and npm at 1.1.0 and 2.0.0: the move is to 1.1.0 and the stored range stays `^1` (Task 13 `an_automatic_upgrade_keeps_the_stored_range`).

## Security checklist (every implementer brief carries it; every review checks it)

- **Threads and races.** Each write is one writer transaction: actor and groups read again (`actor_in`), the precedence and C1 checks, the section check on the rows of that transaction plus the candidate, the row, the event. Two writes of one key serialize on the writer. A live value (`Auth::token_step_up`, the `UpgradeSettings` watch) changes only after the commit. A single-use grant is used once (PR 2). The scheduler is one task of the instance (`ferrobase_log::spawn`), holds no lock across an `.await`, takes the one-run lock as each operation does (`try_take`), and cannot overlap a manual operation; the `set_changed` check runs under that lock.
- **Scope and authority.** The exact need is checked before the body and again in the transaction (ruling 9). `operator.permissions` and `upgrades.resultJob` are never stored or written. The allowlist is static; no `Level::Shard` key, no repeat key, no `packages.*`, `auth.*`, `http.*`, `tls.*`, `serverCode.*`, `storage.*`, `push.*` key is on it. A supervisor value is `lock: "supervisor"`; a shard org refuses each settings write (`settings_supervised`) and reads no stored layer. A deployment value refuses with `set_by_deployment` (also a remove). Endpoint keys need a superuser or both groups, and no env/`.env` secret of the section (C1). `api.tokenStepUp` needs a superuser session (I11). A sensitive value shows only to a caller who may write it (I12). No answer, event, log line or run holds a secret value; a `set_by_deployment` or `invalid_value` message names the key and the source kind, never a value. An automatic upgrade never sets `allowDataLoss`, `grants` or `grantAll`, never moves a major (I7) or to a pre-release, and keeps the stored range (ruling 17).
- **Limits.** Body ≤ 1 MiB (v1 cap); a non-secret value ≤ 16 KiB of JSON text; a secret ≤ `MAX_SECRET_BYTES` (65,536); the path key ≤ 256 bytes, one segment; event values cut to 1 KiB; refusal events bounded per user (PR 2 ruling 12); one attempt per window (`window:` row); busy retries every 5 minutes only inside the window; `_operator_upgrades` ≤ 1,000 `done`/`window:` rows, other rows ≤ 365 days; a result job payload ≤ `MAX_JOB_PAYLOAD`; runs as PR 2.
- **Durability across restarts.** Stored values and the set record are rows. An `attempting` set is never retried: the start marks it `failed` (`interrupted`) before the runs are marked. The `attempting` row commits before the operation begins, so the pre-migration backup holds it. A stored value that does not parse, or a section that fails its check, is dropped from the layer at start (never from the table, never a stop).
- **Descriptors and temp files.** The stored layer is read through `connection::open_unchanged` (no `-wal`/`-shm` file made), and that connection drops at the end of `serve_settings::layers`, before the writer opens. No new temp file: the operations keep their own.
- **Fail-closed defaults.** An unknown key, a key off the allowlist, a stored row off the allowlist → not used. A storage error in the actor, group, row or precedence read → a refusal (`storage`, 500), never a pass. A `read_only` app → 503 `read_only`. An ignored stored `api.tokenStepUp` → `required` (ruling 12). `upgrades.auto` defaults to `off`. A scheduler that cannot resolve its keys or read its table does nothing and writes one `error` line. A missing `ConfigSnapshot` (`dev`) → 503 `unavailable_here` on the write routes.

---

### Task 1: The stored layer of the config crate

**Files:**
- Modify: `crates/ferrobase-config/src/layers.rs` (`Source` `:36-49`, `describe` `:54-65`, `Layers` `:70-87` and its `Debug` `:90-101`, `raw` `:312-339`)
- Modify: `crates/ferrobase/src/config_view.rs:48-58` (`Source::Stored => SourceKind::Database`), `crates/ferrobase/src/shard_settings.rs:500-504` (`Source::Stored` counts as a value of the org: `true`), `crates/ferrobase/src/serve_settings.rs:562-570` (`stored` and `stored_ignored` empty for now; the only full literal of `Layers`; `shard_settings.rs` and the other literals use `..Layers::default()` and need no change)
- Test: `crates/ferrobase-config/tests/layers.rs`

**Interfaces:**
- Produces: `Layers { pub stored: BTreeMap<String, Raw>, pub stored_ignored: BTreeMap<String, String>, … }` (the binary fills `stored` with ruling 2's `Raw`; `stored_ignored` is ruling 30's carrier); `Source::Stored`; `Layers::drop_stored(&mut self, keys: &[&str])`; `Layers::stored_source(&self, key) -> Option<&Raw>` is not needed (use the field).

- [ ] **Step 1: Write the failing tests** (`test_keys()` plus `seed.number` as `l1_sources_in_order` adds it: `package.json` is read only below an `AppKey`, and `probe` is none; `probe.host` is the `Place::Deployment` key and `probe.secret` the secret of `test_keys()`, `registry.rs:390-397`):

```rust
#[test] fn a_stored_value_is_below_the_file_and_above_package_json() {
    // stored seed.number = Texts(["5"]) and package.json seed.number = 7 → (Texts ["5"], Source::Stored)
    // + file seed.number = 6 → Source::File; + env → Env; + flag → Flag
    // remove the stored row → Source::Package
}
#[test] fn a_stored_value_serves_a_deployment_key_and_never_a_secret() {
    // stored probe.host → Some(Stored); package.json probe.host is still refused by check (unchanged)
    // stored probe.secret → raw(..) is None
}
#[test] fn drop_stored_removes_only_the_named_keys()
#[test] fn the_stored_source_is_the_database_in_a_message()   // Source::Stored.describe("probe.number") == "the database"
#[test] fn the_debug_of_layers_names_no_stored_value()       // format!("{layers:?}") holds the key, never MARKER
```

- [ ] **Step 2: Run, see them fail.** `$E cargo test -p ferrobase-config --test integration -- layers::` — FAIL on the source assertions (stub: the field exists, `raw` does not read it).
- [ ] **Step 3: Implement.** In `raw`, after the file block and before the `Place::Deployment` return: `if let Some(raw) = self.stored.get(key) { return Some((raw.clone(), Source::Stored)) }`. `describe(Stored)` = `"the database"`. The `Debug` lists the stored keys only.
- [ ] **Step 4: Run, see them pass.** Step 2 command; `$E cargo nextest run -p ferrobase --test integration -E 'test(/^(config_cli|serve_settings|shard_settings|operator_settings_read)::/)'` — PASS.
- [ ] **Step 5: Checks.** fmt; `$E cargo clippy --workspace --all-targets -- -D warnings` (`Layers`, `Source`); `$E cargo clippy --workspace --lib --bins -- -D warnings`; rustdoc.
- [ ] **Step 6: Commit** `config: a stored layer below the file and above package.json` (paths of Files).

---

### Task 2: The section `upgrades` and its windows

**Files:**
- Create: `crates/ferrobase/src/upgrade_settings.rs`
- Modify: `crates/ferrobase/src/lib.rs` (`pub mod upgrade_settings;`; `Settings` `:260-…` gets `pub upgrades: UpgradeSettings`), `crates/ferrobase/src/serve_settings.rs` (`SERVE_KEY_GROUPS` `:90-108` gets `upgrade_settings::KEYS`; `read` `:211-259` resolves it), `crates/ferrobase-config/src/app_keys.rs` (`AppKey::Upgrades` = `"upgrades"`, `ALL: [AppKey; 15]`, module doc), `crates/ferrobase/tests/fixtures/keys.txt` (4 lines, key order: `upgrades.auto Start Org false - dev`, `upgrades.resultJob …`, `upgrades.timeZone …`, `upgrades.window …`, each `dev`: ruling 27), `serve_settings.rs` `DEV_KEY_GROUPS` (`:113-114`) gets `upgrade_settings::KEYS`; `serve_settings::read` writes the warn line `auto_upgrades_on` (ruling 35)
- Test: `crates/ferrobase/tests/upgrade_settings.rs` (new)
- Docs: README "Configuration": a paragraph **Automatic upgrades** (the four keys, defaults, the window rules, DST, the warn line).

**Interfaces:**
- Produces:
  - `pub const KEYS: &[KeySpec]`.
  - `pub struct UpgradeSettings { pub auto: bool, pub window: Window, pub zone: chrono_tz::Tz, pub result_job: Option<ResultJob> }` (`Clone, Debug, PartialEq`; `Default` = off, `03:00-05:00`, `UTC`, none).
  - `pub struct Window { start: u16, end: u16 }` (minutes of the day), `Window::parse(&str) -> Option<Window>` (`HH:MM-HH:MM`, 00-23 and 00-59, start ≠ end).
  - `pub struct ResultJob { pub package: String, pub job: String }` (`<package>.<job>`, package name rules, job `[a-zA-Z][a-zA-Z0-9_]*`).
  - `impl UpgradeSettings { pub fn resolve(layers: &Layers, registry: &Registry) -> anyhow::Result<UpgradeSettings>; pub fn window_at(&self, now_ms: i64) -> WindowAt }`.
  - `pub enum WindowAt { Inside { start_ms: i64, end_ms: i64 }, Before { start_ms: i64 } }` (UTC ms; `Before` names the next start).
  - `pub fn warn_at_start(&self, layers: &Layers, registry: &Registry)`: the warn line `auto_upgrades_on` (fields `key`, `source`) when `auto` is on from `Source::Package` or `Source::Stored`. `serve_settings::read` calls it once; `resolve` writes no line (ruling 35).

- [ ] **Step 1: Write the failing tests:**

```rust
#[test] fn the_defaults_are_off_three_to_five_utc()
#[test] fn each_value_parses_from_each_source()            // flag, env, file, package.json ("on", "22:30-01:15", "Europe/Berlin", "crm.upgraded")
#[test] fn a_wrong_value_is_invalid_config_and_names_no_value() {
    // auto "yes"; window "03:00-03:00", "3-5", "24:00-01:00"; timeZone "Mars/Base"; resultJob "crm", "Bad.x", "crm.x-y"
    // message names the key and its source; ferrobase.upgrades.nope in package.json is refused
}
#[test] fn a_window_across_midnight_holds_both_sides() {
    // 22:00-02:00 UTC: at 23:00 → Inside{22:00, 02:00 next day}; at 01:00 → Inside{22:00 day before, 02:00}; at 12:00 → Before{22:00}
}
#[test] fn a_start_in_a_dst_gap_moves_to_the_first_valid_minute() {
    // Europe/Berlin, window 02:30-04:00, the day of the spring change (2027-03-28): start = 03:00 local (01:00 UTC)
}
#[test] fn a_repeated_local_time_uses_its_first_instance() {
    // Europe/Berlin, window 02:30-04:00, 2027-10-31: start = the first 02:30 (00:30 UTC)
}
#[test] fn auto_on_from_package_json_warns_once()           // one warn auto_upgrades_on naming upgrades.auto and package.json; from a flag: none
#[test] fn dev_reads_the_upgrades_keys()                    // `ferrobase dev` with package.json upgrades.* set starts (dev_command helper); a wrong upgrades.window refuses as in serve
```

- [ ] **Step 2: Run, see them fail.** `$E cargo nextest run -p ferrobase --test integration -E 'test(/^upgrade_settings::/)'` — FAIL on the assertions (stub `resolve` gives `Default`, `window_at` gives `Before{0}`).
- [ ] **Step 3: Implement.** The parse from `scalar` (`serve_settings.rs:382`). `window_at`: local date of `now` in `zone`; candidate starts for yesterday, today and tomorrow; a gap → `LocalResult::None` → add one minute until it maps; a fold → `.earliest()`; the end = start + the length of the window in minutes (end < start: + 24 h).
- [ ] **Step 4: Run, see them pass.** Step 2 command; `$E cargo nextest run -p ferrobase --test integration -E 'test(/^(serve_settings|shard_settings|convert_settings|config_cli|readme)::/)'`; `$E cargo test -p ferrobase-config --test integration`; `$E cargo test -p ferrobase-router --lib` and `$E cargo test -p ferrobase-router --test integration -- settings:: org_files::` (the router reads `keys.txt`) — PASS.
- [ ] **Step 5: Checks.** fmt; workspace clippy (`AppKey`, `keys.txt`, `Settings`); lib/bins clippy; rustdoc.
- [ ] **Step 6: Commit** `serve: the section upgrades and its windows`.

---

### Task 3: The allowlist, the stored rows at start, and the section checks

**Files:**
- Create: `crates/ferrobase/src/stored_settings.rs`
- Modify: `crates/ferrobase/src/serve_settings.rs` (`layers` `:543-571` fills `stored` from `stored_settings::read_rows(data)`), `crates/ferrobase/src/lib.rs` (`start`: after `resolve_package_settings` `:1650-1655` the `pkg.` filter of ruling 4 and the fallback of the `pkg.<n>` sections; `read` path: the fallback of `backup`, `mail`, `upgrades`, `api` before each resolve — `serve_settings::read` `:211-259` and `auth_start` `lib.rs:632-…`), `crates/ferrobase/src/config_view.rs` (`ConfigSnapshot` gets `started_at: i64`; the destructure at `:81` takes the new field; the ignored keys are `layers.stored_ignored`, ruling 30), `crates/ferrobase/src/operation/record.rs:15` (`database_file` becomes `pub(crate)`), `crates/ferrobase/src/backup_command.rs:231,275`, `crates/ferrobase/src/config_command.rs:516-519`, `crates/ferrobase/src/seed_command.rs:172` (the fallback before each resolve, ruling 30), `crates/ferrobase/src/package_settings.rs:34` (`resolve_package_settings` on `&[Package]`, ruling 5), `crates/ferrobase-auth/src/settings.rs:367-374` (the `api_token_step_up_off` warn for `Source::Stored` too, source `the database`)
- Test: `crates/ferrobase/tests/stored_settings.rs` (new; rows are written to `_settings` of a stopped server's database with `ferrobase_data::connection::open` and a static `INSERT` with bound values: a test seed of what Task 8 writes)
- Docs: README "Configuration": the sources list gets "the database (a value that an operator wrote)" between the file and `package.json`; a paragraph **Stored values** (the allowlist table of spec 2 with groups, the start rules, the two error lines, `config show` source).

**Interfaces:**
- Produces:
  - `pub enum Applies { Now, Restart }`; `pub enum CheckSection { Api, Upgrades, Backup, Mail, Package(String) }`.
  - `pub struct AllowEntry { pub section: CheckSection, pub applies: Applies, pub secret: bool, pub endpoint: bool, pub sensitive: bool }` and `pub fn allow_entry(key: &str, registry: &Registry) -> Option<AllowEntry>` (core keys of spec 2 by name; `pkg.<n>.<k>` when the registry declares it for an installed package; a secret only when it is `Place::Secret`, on spec 2's list or a declared package secret, and not a repeat key).
  (The need of a key, ruling 9, is `needs` of Task 8: it returns the `WriteNeed` of Task 4.)
  - `pub struct StoredRows { pub rows: BTreeMap<String, StoredRow>, pub unread: bool }`, `pub struct StoredRow { pub value: serde_json::Value, pub updated_at: i64, pub updated_by: Option<String> }`; `pub fn read_rows(data: &Path) -> StoredRows` (ruling 2/3/27; never an error: a fault is `unread` and one `error` line `stored_settings_unread`).
  - `pub fn raw_of(value: &Value) -> Raw` (ruling 2).
  - `pub struct CheckContext<'a> { pub data: &'a Path, pub env: &'a EnvValues, pub public_host: Option<&'a str>, pub packages: &'a [Package] }` (`packages` empty for a command with no app; the write path gives `ConfigSnapshot.packages` and `ConfigSnapshot.auth.public_url`'s host); `pub fn check_section(section: &CheckSection, layers: &Layers, registry: &Registry, ctx: &CheckContext) -> anyhow::Result<()>` (ruling 5).
  - `pub fn fall_back(layers: &mut Layers, registry: &Registry, ctx: &CheckContext, sections: &[CheckSection]) -> BTreeMap<String, &'static str>` (I1: for each section whose check fails, drop its rows (`api.tokenStepUp` is settled earlier, in `serve_settings::layers`, by its key-local parse: replaced with `required`, rulings 12 and 30), one `error` line `stored_settings_ignored` {section, keys}; gives the ignored keys with a reason).

- [ ] **Step 1: Write the failing tests:**

```rust
#[test] fn the_allowlist_is_spec_2() {
    // set of allow_entry(..).is_some() keys over the serve registry plus the package withkeys of tests/fixtures/ops/withkeys
    // (config color, secret apiKey; as operator_settings_read.rs installs it):
    // == {api.tokenStepUp, upgrades.auto, upgrades.window, upgrades.timeZone, backup.schedule, backup.keep, backup.target,
    //     backup.s3.{bucket,endpoint,region,prefix,pathStyle,accessKeyId,secretAccessKey}, mail.from, mail.replyTo, mail.transport,
    //     mail.smtp.{host,port,security,username,pool,timeoutSeconds,password}, pkg.withkeys.color, pkg.withkeys.apiKey}
    // operator.permissions, upgrades.resultJob, packages.npmTokens, backup.dir, auth.stepUpMinutes → None
    // endpoint set and sensitive set == C1 and I12 lists
}
#[test] fn config_show_names_the_database() {
    // stopped server, row ("backup.keep", "9"); `ferrobase config show --data` line `backup.keep = 9  # the database`;
    // a flag --set backup.keep=3 wins: `# the flag --set backup.keep`; no -wal or -shm file appears in db/
}
#[test] fn a_row_off_the_allowlist_is_ignored_with_one_line() {
    // rows ("http.port", "1"), ("pkg.gone.x", "\"a\""), ("backup.keep", "not json"): serve starts; each one error line
    // stored_setting_ignored with key and reason (off_allowlist / unknown_key / not_json); no line holds the value text
}
#[test] fn the_org_setting_row_is_silent()               // row requireMfa=true: no stored_setting_ignored line
#[test] fn a_bad_stored_section_is_dropped_at_start() {
    // row mail.smtp.port = 0 with mail.transport = smtp from a flag: start ok; one error line stored_settings_ignored section mail,
    // keys [mail.smtp.port]; GET operator/settings later shows the default port (Task 10 asserts ignored: true)
}
#[test] fn a_stored_s3_target_with_no_key_is_dropped_at_start()   // rows backup.target=s3 + bucket + schedule, no key: start ok (start_key fallback)
#[test] fn an_ignored_stored_token_step_up_is_required() {
    // row api.tokenStepUp = "maybe", package.json api.tokenStepUp = off → AuthSettings value Required (I2), one error line
}
#[test] fn a_stored_off_warns_with_source_database()        // row api.tokenStepUp = "off": warn api_token_step_up_off, source "the database"
#[test] fn a_stored_auto_on_warns()                        // row upgrades.auto = "on": warn auto_upgrades_on with source the database
#[test] fn backup_now_reads_the_stored_value()             // row backup.keep = 2; `ferrobase backup now --data` x3 then list → 2 sets kept
#[test] fn a_database_that_does_not_open_gives_no_stored_layer() // db/ file of junk bytes: config show runs, one error line stored_settings_unread
```

- [ ] **Step 2: Run, see them fail.** `$E cargo nextest run -p ferrobase --test integration -E 'test(/^stored_settings::/)'` — FAIL on the assertions (stub: `read_rows` empty, `allow_entry` `None`).
- [ ] **Step 3: Implement** rulings 2-5, 12 (the layer part), 27, I1, I2, I4. `read_rows` follows `operator_rows_unchanged` (`operation/record.rs:62-73`): `database_file`, `open_unchanged(&file, false)`, `has_table(conn, "_settings")`, `SELECT key, value, updated_at, updated_by FROM _settings ORDER BY key`. Extend `AuthSettings::load`'s warn (`crates/ferrobase-auth/src/settings.rs:367`) to `Source::Stored`. `ConfigSnapshot.started_at` = the auth timer's now at the start.
- [ ] **Step 4: Run, see them pass.** Step 2 command; `$E cargo nextest run -p ferrobase --test integration -E 'test(/^(config_cli|config_secret_cli|serve_settings|backup_cli|backup_service|mail_serve|operator_settings_read|shard_open|dev_session|test_server|readme)::/)'`; `$E cargo test -p ferrobase-auth --test integration -- settings:: operator_settings::` — PASS.
- [ ] **Step 5: Checks.** fmt; workspace clippy; lib/bins clippy; rustdoc.
- [ ] **Step 6: Commit** `serve: the allowlist and the stored values of the operator at start`.

---

### Task 4: Auth: the write transaction, the event kinds and the live `api.tokenStepUp`

**Files:**
- Create: `crates/ferrobase-auth/src/operator_settings.rs`
- Modify: `crates/ferrobase-auth/src/lib.rs`, `crates/ferrobase-auth/src/service.rs` (`Auth` `:302-…` field `token_step_up: watch::Sender<TokenStepUp>`, set at open), `crates/ferrobase-auth/src/operator_grants.rs:684` (reads the cell), `crates/ferrobase-auth/src/operator.rs` (`OPERATOR_EVENTS` `:241-245`: the seven kinds with keys `key, value, old, new, changed, truncated, runId, reason, count`), `crates/ferrobase-auth/src/events.rs:10` (`EVENTS`), `crates/ferrobase-auth/src/manage.rs:156` (`actor_in` stays `pub(crate)`; used in the new module)
- Test: `crates/ferrobase-auth/tests/operator_settings_write.rs` (new), `crates/ferrobase-auth/tests/whole.rs` (`events_table_is_the_spec` stays green: the new kinds are operator kinds)

**Interfaces:**
- Produces (`ferrobase_auth::operator_settings`):
  - `pub enum SettingChange { Set(serde_json::Value), Remove }`.
  - `pub enum WriteNeed { SuperuserSession, Groups(Vec<OperatorGroup>), SuperuserOr(Vec<OperatorGroup>) }` (`Clone`); `pub fn need_holds(need: &WriteNeed, actor: &Actor, caller_kind: SessionKind, groups: &GroupSet) -> bool`.
  - `pub struct SettingWrite { pub key: String, pub change: SettingChange, pub need: WriteNeed, pub call_group: OperatorGroup, pub sensitive: bool, pub kind: &'static str }` (`kind` is `operator.settings.set`, `operator.settings.removed` or `operator.settings.api_token_step_up`).
  - `pub type SettingCheck = Box<dyn FnOnce(&BTreeMap<String, Value>) -> Result<Option<Value>, AuthError> + Send>` (the rows after the change → the value in use before the write, or a refusal).
  - `pub struct SettingWritten { pub removed: bool, pub old: Option<Value> }`.
  - `impl Auth { pub fn operator_setting_write(&self, caller: &Caller, actor: &Actor, write: SettingWrite, check: SettingCheck, source: &Source) -> AuthResult<SettingWritten>; pub fn token_step_up(&self) -> TokenStepUp; pub fn set_token_step_up(&self, value: TokenStepUp); pub fn operator_event(&self, kind: &str, event: OperatorEvent<'_>) -> AuthResult<()> }` (the last for the system actor of G15).
  - `pub const MAX_SETTING_JSON: usize = 16 * 1024`, `pub const EVENT_VALUE_BYTES: usize = 1024`.

- [ ] **Step 1: Write the failing tests** (`TestAuth` with roles `owner,member`, permissions `{"owner":["settings:backup","settings:mail","secrets:mail"],"member":["backups"]}`):

```rust
#[tokio::test] async fn a_write_stores_the_row_and_its_event() {
    // owner session: Set(json!("0 3 * * *")) backup.schedule, check returns Ok(Some(json!("0 2 * * *")))
    // _settings row: value "\"0 3 * * *\"", updated_by = owner id; one event operator.settings.set
    // detail {group:"settings:backup", fn:"set", outcome:"ok", key, value:"0 3 * * *", old:"0 2 * * *"}
}
#[tokio::test] async fn a_remove_deletes_the_row_and_says_if_one_went()   // removed true; again: removed false, still one event each (old = in use)
#[tokio::test] async fn a_lost_group_in_the_transaction_is_forbidden() {
    // read the owner's actor (role owner), then a superuser sets that user's role to member, then call the write with the
    // stale actor → forbidden (actor_in reads the new role), no row, one bounded event outcome forbidden
}
#[tokio::test] async fn an_ended_session_in_the_transaction_is_session_ended()
#[tokio::test] async fn a_refused_check_writes_nothing()   // check Err(invalid_value) → that error; no row, no event
#[tokio::test] async fn a_long_value_is_cut_in_the_event() {
    // value of 3 KiB JSON text → detail.value is a string of ≤ 1024 bytes, truncated: true; the row holds the whole value
}
#[tokio::test] async fn a_sensitive_key_has_no_value_in_its_event()  // detail {key, changed:true}, no value/old keys
#[tokio::test] async fn the_token_step_up_cell_is_read_by_the_step_up_check() {
    // settings Required; set_token_step_up(Off); a superuser token with no grant → NotRequired; set back → grant_missing
}
#[tokio::test] async fn a_package_or_impersonation_caller_is_not_allowed()
#[tokio::test] async fn the_system_event_writer_writes_an_auto_upgrade_row()  // operator_event with Actor::System: user null, detail group packages
```

- [ ] **Step 2: Run, see them fail.** `$E cargo test -p ferrobase-auth --test integration -- operator_settings_write::` — FAIL on the assertions (stubs: `Ok(SettingWritten{removed:false, old:None})` and no row; `token_step_up` gives the settings value).
- [ ] **Step 3: Implement** rulings 10-12. One `system_write_as(actor.audit_kind(), …)`: `actor_in`; `need_holds` on `self.operator_groups(&actor_in)` (a refusal returns `forbidden` through a kept refusal, and after the rollback `operator_refused(actor, kind, Some(group), Some(fn), source)`); `SELECT key, value FROM _settings WHERE instr(key, '.') > 0`; the rows after the change; `check`; `INSERT … ON CONFLICT (key) DO UPDATE` or `DELETE FROM _settings WHERE key = ?1`; `record_operator_in`. The key is bound, never in SQL text.
- [ ] **Step 4: Run, see them pass.** Step 2 command; `$E cargo test -p ferrobase-auth --test integration -- operator_step_up:: operator_grants:: events_read:: whole:: settings::` — PASS.
- [ ] **Step 5: Checks.** fmt; workspace clippy (`Auth`, `EVENTS`); lib/bins clippy; rustdoc.
- [ ] **Step 6: Commit** `auth: the operator write of a stored setting, its events and the live token step-up`.

---

### Task 5: Auth: the operator path of the secrets and of `requireMfa`

**Files:**
- Modify: `crates/ferrobase-auth/src/config_secrets.rs` (`Secrets::operator_set`, `operator_remove` beside `set` `:233` and `remove` `:293`; `superuser_only` `:578` stays for the CLI path), `crates/ferrobase-auth/src/ops.rs` (`settings_set` `:2235-2252`: a shared inner `org_setting_write(auth, actor, key, value, extra)`; new `pub fn operator_mfa_set(auth, actor, kind, value, source) -> AuthResult<Value>`, the signature of Interfaces)
- Test: `crates/ferrobase-auth/tests/operator_secrets.rs` (new)

**Interfaces:**
- Consumes: Task 4 `WriteNeed`, `need_holds`, the new event kinds.
- Produces: `impl Secrets { pub fn operator_set(&self, auth: &Auth, actor: &Actor, kind: SessionKind, key: &str, value: Zeroizing<String>, need: &WriteNeed, source: &Source) -> AuthResult<SecretView>; pub fn operator_remove(&self, auth: &Auth, actor: &Actor, kind: SessionKind, key: &str, need: &WriteNeed, source: &Source) -> AuthResult<bool>; pub fn deployment_source(&self, key: &str) -> Option<SecretSource> }`; `ops::operator_mfa_set(auth: &Auth, actor: &Actor, kind: SessionKind, value: bool, source: &Source) -> AuthResult<Value>`.

- [ ] **Step 1: Write the failing tests** (roles `owner,member`; permissions `{"owner":["secrets:mail","mfa"]}`; secret keys `mail.smtp.password`, `backup.s3.secretAccessKey`):

```rust
#[tokio::test] async fn a_role_with_the_secret_group_sets_and_removes_a_secret() {
    // owner: operator_set mail.smtp.password → view source database; list shows set; one event operator.secrets.set {key};
    // no secret.set row; generation +1; operator_remove → true, event operator.secrets.removed {key}
    // no event detail and no error text holds the value MARKER
}
#[tokio::test] async fn an_env_secret_refuses_with_set_by_deployment()   // env FERROBASE_MAIL_SMTP_PASSWORD: set and remove → 409 set_by_deployment, message names the key and "env"
#[tokio::test] async fn a_role_without_the_group_is_forbidden()          // backup.s3.secretAccessKey → forbidden (before and in the transaction), bounded event
#[tokio::test] async fn the_cli_path_keeps_its_rules()                   // Secrets::set as Actor::Cli still writes secret.set; a non-superuser user → forbidden
#[tokio::test] async fn the_mfa_write_writes_both_events() {
    // owner: operator_mfa_set(true) → requireMfa true; events mfa.required_changed {value:true} and operator.mfa.set {value:true, group:"mfa", fn:"set"}
    // a member → forbidden; a supervised auth (supervise({"requireMfa"})) → shard_level_key
}
```

- [ ] **Step 2: Run, see them fail.** `$E cargo test -p ferrobase-auth --test integration -- operator_secrets::` — FAIL (stubs give `forbidden`).
- [ ] **Step 3: Implement** rulings 13, 14. `operator_set`: `check_key`, `check_value`, not a repeat key (`invalid_request` "a list secret is not written here"), `deployment_source` (env or `.env` in `self.env`) → `set_by_deployment`, `need_holds` before, `refuse_held_key`, then the write of `set` with `need_holds` in place of `superuser_only` in the transaction and `record_operator_in(tx, "operator.secrets.set", …)` in place of `note_from(… "secret.set" …)`.
- [ ] **Step 4: Run, see them pass.** Step 2 command; `$E cargo test -p ferrobase-auth --test integration -- config_secrets:: mfa:: whole::`; `$E cargo nextest run -p ferrobase --test integration -E 'test(/^(config_secret_cli|shard_settings)::/)'` — PASS.
- [ ] **Step 5: Checks.** fmt; `$E cargo clippy -p ferrobase-auth -p ferrobase --all-targets -- -D warnings`; lib/bins clippy; rustdoc.
- [ ] **Step 6: Commit** `auth: the operator writes of the secrets and of requireMfa`.

---

### Task 6: Data: the set record `_operator_upgrades`, and the uninstall of stored package rows

**Files:**
- Create: `crates/ferrobase-data/src/operator_upgrades.rs`
- Modify: `crates/ferrobase-data/src/lib.rs`, `crates/ferrobase-data/src/database.rs` (DDL at open after `OPERATOR_RUNS_DDL`), `crates/ferrobase-data/src/uninstall.rs:274-276` (`DELETE FROM _settings WHERE key >= ?1 AND key < ?2` with `secret_range(package)`, reported as `_settings`; a database with no `_settings` table: skip with `has_table`), `crates/ferrobase/tests/reserved_names.rs:66` (`NAMED_CORE_TABLES` gets `_operator_upgrades`), `crates/ferrobase/tests/serve.rs:179-205` (the table list of `serve_names_the_package_and_file_of_a_migration_with_a_sql_error_and_applies_nothing` gets `_operator_upgrades`)
- Test: `crates/ferrobase-data/tests/operator_upgrades.rs` (new), `crates/ferrobase-data/tests/uninstall.rs`

**Interfaces:**
- Produces (`ferrobase_data::operator_upgrades`): `pub const OPERATOR_UPGRADES_DDL: &str`; `pub enum SetState { Attempting, Done, Failed, Refused }` (`as_str`, `parse`); `pub const KEEP_DONE: i64 = 1_000`, `pub const KEEP_FAILED_DAYS: i64 = 365`; `pub fn window_key(start_ms: i64) -> String` (`window:<ms>`); `pub fn set_key(packages: &[(String, String)]) -> String` (sorted `name@version`, joined by `,`); `Database::{upgrade_set(&self, key) -> Result<Option<(SetState, Option<String>)>, QueryError>, upgrade_put(&self, key, state, run: Option<&str>) -> Result<(), WriteError>, upgrade_remove(&self, key) -> Result<bool, WriteError>, upgrades_at_start(&self) -> Result<Vec<(String, Option<String>)>, WriteError>}` (`upgrade_remove` deletes the row of a set that ended transient, ruling 34; `upgrade_put` trims, ruling 26; `upgrades_at_start` makes each `attempting` set `failed` and gives `(set_key, run)`, and makes each `window:` row `done`, ruling 22).

- [ ] **Step 1: Write the failing tests:**

```rust
#[test] fn a_set_row_keeps_its_state_and_run()     // put attempting → get (Attempting, run); put failed → (Failed, run); upgrade_remove → true, get None; again → false
#[test] fn the_set_key_is_sorted()                 // set_key([("b","2.0.0"),("a","1.1.0")]) == "a@1.1.0,b@2.0.0"
#[test] fn the_start_marks_attempting_sets_failed_and_windows_done()  // sets and window rows: ids of failed set rows == {the attempting set}
#[test] fn the_trim_keeps_1000_done_rows_and_failed_rows_for_365_days() // 1,002 done rows in one tx + a failed row of 366 days + one of 364 days
#[test] fn the_table_survives_a_reopen()
#[test] fn an_uninstall_deletes_the_stored_rows_of_the_package() {    // uninstall.rs: rows pkg.crm.region, pkg.crmx.region, backup.keep → only pkg.crm.region goes
}
```

- [ ] **Step 2: Run, see them fail.** `$E cargo test -p ferrobase-data --test integration -- operator_upgrades:: uninstall::an_uninstall_deletes_the_stored_rows_of_the_package` — FAIL.
- [ ] **Step 3: Implement** ruling 26 with static statements (the `CHECK` of spec 6; `PRIMARY KEY (set_key)`; index on `(state, at)`).
- [ ] **Step 4: Run, see them pass.** Step 2 command; `$E cargo test -p ferrobase-data --test integration -- operator_runs:: database:: uninstall::`; `$E cargo nextest run -p ferrobase --test integration -E 'test(/^(reserved_names|serve|npm_ops|operation_live)::/)'` — PASS.
- [ ] **Step 5: Checks.** fmt; `$E cargo clippy -p ferrobase-data -p ferrobase --all-targets -- -D warnings`; lib/bins clippy; rustdoc.
- [ ] **Step 6: Commit** `data: the record of automatic upgrade sets, and the uninstall of stored package values`.

---

### Task 7: The change gate (M11) and its first product route, `PUT operator/mfa`

**Files:**
- Create: `crates/ferrobase/src/operator_http/gate.rs`, `crates/ferrobase/src/operator_http/settings_write.rs` (only `mfa_set` in this task)
- Modify: `crates/ferrobase/src/operator_http/mod.rs` (`mod gate;`; route `mfa` gets `put` [`mfa.set`] and an `Allow: GET, HEAD, PUT` fallback, `OpRoute::MfaSet` with `need(false, GroupNeed::Any, Some("operator.mfa.set"))`, ruling 31; `grants::create` keeps its own path, ruling 33), `crates/ferrobase/src/operator_http/test_routes.rs:143-180` (the test change uses the gate; the body group is `GateGroup::InBody`)
- Test: `crates/ferrobase/tests/operator_api.rs` (the test change cases stay green), `crates/ferrobase/tests/operator_settings_write.rs` (new; the mfa cases)
- Docs: README "Operator functions for an app": `PUT mfa`, and `mfa.set` in the route names of the log line.

`PUT mfa` lands here so that the gate has a product caller (else `cargo clippy --workspace --lib --bins` finds dead code). It uses Task 5 `ops::operator_mfa_set`; answer `200 {requireMfa, dryRun}`.

**Interfaces:**
- Consumes: `access::checked`, `grant_header`, `refusal_of`, `Auth::operator_refused`.
- Produces:
  - `pub(crate) enum GateGroup { Before { need: WriteNeed, call_group: OperatorGroup, event: &'static str, function: &'static str }, InBody }`.
  - `pub(crate) struct Gated { pub(crate) caller: OperatorCaller, pub(crate) bytes: Bytes, call_group: Option<OperatorGroup>, function: Option<String> }`.
  - `pub(crate) async fn open(api: &DataApi, checked: OperatorCaller, route: OpRoute, parts: &Parts, body: &mut Option<Body>, group: GateGroup, logged: &mut Logged) -> Result<Gated, Refusal>` (`checked` is the caller that `answer` got from `access::checked`; ruling 6).
  - `impl Gated { pub(crate) fn hold_group(&mut self, group: OperatorGroup, function: String, event: Option<&'static str>) -> Result<(), Refusal>` (the post-body group, with the bounded event when `event` is set); `pub(crate) async fn step_up(self, headers: &HeaderMap, need: StepUpNeed, request_id: &str) -> Result<(OperatorCaller, StepUpProof), Refusal> }`.

- [ ] **Step 1: Write the failing tests** in `operator_api.rs`:

```rust
#[tokio::test] async fn the_gate_refuses_before_the_body_for_a_path_group() {
    // PUT mfa (GateGroup::Before{need: Groups([mfa])}) as a member with backups only → 403 forbidden at once with a
    // body that never ends; one bounded event operator.mfa.set with group "mfa", outcome forbidden
}
#[tokio::test] async fn a_post_body_forbidden_of_the_test_change_writes_no_event() {
    // test change {group:"restore"} as a member with backups → 403 forbidden through the gate (GateGroup::InBody,
    // hold_group with event None); no new _auth_events row (the test change has no kind, PR 2 ruling 22)
}
#[tokio::test] async fn the_test_change_runs_on_the_gate()   // the PR 2 cases of the_test_change_runs_the_step_up_check pass unchanged
// operator_settings_write.rs:
#[test] fn the_mfa_write_needs_its_group_and_step_up() {
    // mfa holder fresh: PUT mfa {requireMfa:true} → 200 {requireMfa:true, dryRun:false}; GET mfa → true; events mfa.required_changed + operator.mfa.set
    // stale → reauth_required; member → forbidden before the body, one bounded event; dryRun → no change; {requireMfa:"x"} → invalid_request (fixed text)
}
#[tokio::test] async fn the_mfa_write_of_a_shard_org_keeps_its_rule()  // supervisor holds requireMfa → 403 shard_level_key; else 200
```

- [ ] **Step 2: Run, see them fail.** `$E cargo nextest run -p ferrobase --test integration -E 'test(/^(operator_api|operator_settings_write)::/)'` — FAIL on the new cases (stub gate gives no refusal; the mfa route answers 404).
- [ ] **Step 3: Implement** rulings 6, 7, 31. The gate keeps the order: (`answer` already ran `access::checked`, route need `GroupNeed::Any`) → `Before` need via `need_holds` (`forbidden` + `operator_refused(actor, event, Some(&call_group), Some(function), source)`) → `read_body`.
- [ ] **Step 4: Run, see them pass.** Step 2 command; `$E cargo nextest run -p ferrobase --test integration -E 'test(/^(operator_runs|operator_reads|operator_settings_read)::/)'` — PASS.
- [ ] **Step 5: Checks.** fmt; `$E cargo clippy -p ferrobase --all-targets -- -D warnings`; lib/bins clippy; rustdoc.
- [ ] **Step 6: Commit** `serve: one change gate for the operator change routes, and the operator write of requireMfa`.

---

### Task 8: `PUT`/`DELETE operator/settings/{key}` for the non-secret keys

**Files:**
- Modify: `crates/ferrobase/src/operator_http/settings_write.rs` (Task 7 created it with `mfa_set`)
- Modify: `crates/ferrobase/src/operator_http/mod.rs` (routes `settings/{key}` `put`+`delete` [`settings.set`, `settings.remove`] with an `Allow: PUT, DELETE` fallback, `OpRoute::{SettingsSet, SettingsRemove}` with the `Need.event` of ruling 31, `OperatorService::{with_supervised, with_upgrades(Arc<watch::Sender<UpgradeSettings>>)}`; the public host of the SMTP check is `config.auth.public_url`'s host, so no builder for it), `crates/ferrobase/src/instance.rs:600-604` (the builders; one `watch::channel(settings.upgrades)` in an `Arc`, which Task 13's scheduler subscribes to). `dev` needs no change: its `OperatorService` has no config (`dev/session.rs:2083`), so the write routes answer `unavailable_here`.
- Test: `crates/ferrobase/tests/operator_settings_write.rs` (new; a `serve` of the example as `operator_settings_read.rs` does, `--set auth.roles=owner,member`, permissions as each test needs)
- Docs: README "Operator functions for an app": the two routes in the table, `settings.set`/`settings.remove` in the route names of the log line, a part **Settings writes** (body, answers, the order of the refusals, the error codes of spec 3 and `settings_supervised`, dry run, step-up, `appliesAt`, the events).

**Interfaces:**
- Consumes: Tasks 1-4 and 7.
- Produces: answers of spec 3; `pub(crate) fn needs(key: &str, entry: &AllowEntry) -> WriteNeed` (ruling 9); `pub(crate) fn effective(snapshot: &ConfigSnapshot, rows: &BTreeMap<String, Value>, key: &str) -> anyhow::Result<(Value, SourceKind)>` (Task 10 uses it); the live apply: `api.tokenStepUp` → `auth.set_token_step_up`, `upgrades.*` → `UpgradeSettings::resolve` on the snapshot layers with the rows after the commit, `send_replace`.

- [ ] **Step 1: Write the failing tests:**

```rust
#[test] fn a_superuser_session_writes_and_removes_a_restart_key() {
    // PUT settings/backup.keep {value: 9} after a fresh sign-in → 200 {key, value:9, source:"database", appliesAt:"restart", pending:true, dryRun:false}
    // DELETE → 200 {key, removed:true, source:"default", appliesAt:"restart", pending:false, dryRun:false}; events set then removed
}
#[test] fn a_dry_run_writes_nothing_and_needs_no_step_up()     // stale session: PUT {value:9, dryRun:true} → 200 dryRun true; no row, no event; DELETE ?dryRun=true same
#[test] fn a_write_needs_step_up()                               // stale session → 403 reauth_required, no reason
#[test] fn a_deployment_value_refuses_and_the_twin_writes() {
    // for each of --set backup.keep=3, FERROBASE_BACKUP_KEEP (process env), .env, ferrobase.toml: PUT backup.keep → 409 set_by_deployment,
    // message names backup.keep and the source kind, not "3"; DELETE too. Twin: no such source → 200 (carried PR 2 item)
}
#[test] fn the_token_step_up_is_a_superuser_session_write() {
    // superuser session: PUT api.tokenStepUp "off" → 200 appliesAt now; then a superuser token with no grant passes the test change
    // (live); event operator.settings.api_token_step_up {key, old:"required", new:"off"}
    // a superuser token with a settings:api grant → 403 reauth_required reason session_only; a role with settings:api → 403 forbidden
}
#[test] fn an_endpoint_key_needs_the_secret_group_and_no_env_secret() {   // Review Focus 1
    // roles: mailer [settings:mail], mailadmin [settings:mail, secrets:mail]; FERROBASE_MAIL_SMTP_PASSWORD set:
    // mailer PUT mail.smtp.host → 403 forbidden; mailer PUT mail.from → 200; superuser PUT mail.smtp.host → 409 set_by_deployment;
    // without the env secret: mailadmin → 200; mailer → 403
    // a package endpoint key: role pkgread [settings:pkg.withkeys] PUT pkg.withkeys.color → 403 forbidden; pkgsecret
    // [settings:pkg.withkeys, secrets:pkg.withkeys] → 200; with FERROBASE_PKG_WITHKEYS_API_KEY set → superuser 409 set_by_deployment
}
#[test] fn an_upgrades_key_needs_the_packages_group_and_applies_now()  // [settings:upgrades] → 403; + packages → 200, appliesAt now
#[test] fn the_refusals_come_in_their_order() {
    // PUT settings/nope.key → 404 unknown_setting; settings/operator.permissions, settings/upgrades.resultJob, settings/packages.npmTokens,
    // settings/backup.dir → 403 setting_not_writable; a 300-byte key → 400 invalid_request; settings/a%2Fb → 400 invalid_request
    // a member with no settings group on backup.keep → 403 forbidden before the body (a body that never ends)
}
#[test] fn a_value_that_fails_its_check_is_invalid_value() {
    // backup.keep "x", mail.smtp.port 0, upgrades.window "03:00-03:00", backup.target "s3" with no key and a schedule → 400 invalid_value
    // naming the key; a 17 KiB string → invalid_value; {value:1, extra:1} → invalid_request with the fixed text; not JSON → fixed text
    // PUT ?x=1 → invalid_request
}
#[test] fn two_writes_of_one_key_serialize()     // Review Focus 2: two threads PUT upgrades.window A and B; events in commit order, second old = first new; live value = last
#[test] fn a_written_value_never_stops_the_next_start() // write mail.transport smtp + mail.smtp.host; restart serve: it starts, GET shows source database
#[tokio::test] async fn an_org_of_a_shard_refuses_each_settings_write()  // shard Org: PUT and DELETE (also upgrades.auto) → 409 settings_supervised
#[test] fn a_token_with_a_grant_writes_a_key() // superuser token + grant of settings:backup fn set → 200; of fn remove → 403 reauth_required, reason grant_other_scope
```

- [ ] **Step 2: Run, see them fail.** `$E cargo nextest run -p ferrobase --test integration -E 'test(/^operator_settings_write::/)'` — FAIL on the new statuses (the routes answer 404 through `operator/{*rest}`; then stubs).
- [ ] **Step 3: Implement** rulings 8-12, 15, 16 (the `effective` part). The check closure (ruling 5) takes a clone of the snapshot layers, sets `stored` from the rows of the transaction (`raw_of`, filtered by `allow_entry`), refuses `set_by_deployment` when `layers.raw` with no stored row gives a `Flag`/`Env`/`File` source (`shard_level_key` cannot happen: shard orgs never get here), refuses C1, runs `check_section`, maps a check error to `invalid_value` "the setting <key> does not pass its check" (the message of the check names the key and the source only, never the value; a secret value never reaches it).
- [ ] **Step 4: Run, see them pass.** Step 2 command; `$E cargo nextest run -p ferrobase --test integration -E 'test(/^(operator_api|operator_settings_read|operator_reads|shard_settings|readme)::/)'` — PASS.
- [ ] **Step 5: Checks.** fmt; workspace clippy (`OperatorService`); lib/bins clippy; rustdoc.
- [ ] **Step 6: Commit** `serve: operator writes of the stored settings`.

---

### Task 9: The secret keys on the same route

**Files:**
- Modify: `crates/ferrobase/src/operator_http/settings_write.rs` (a secret key: body `{value: string, dryRun?}`, `value` ≤ `MAX_SECRET_BYTES`; dry run checks the key, the form and `set_by_deployment` only)
- Test: `crates/ferrobase/tests/operator_settings_write.rs`
- Docs: README "Operator functions for an app": secrets (no value back, `set_by_deployment` for env/`.env`, events).

**Interfaces:**
- Consumes: Task 5 `Secrets::operator_set/operator_remove`.
- Produces: `PUT settings/<secret>` → `200 {key, source:"database", appliesAt, pending, dryRun}` (no `value`).

- [ ] **Step 1: Write the failing tests:**

```rust
#[test] fn a_secret_write_answers_no_value() {
    // owner with secrets:mail: PUT settings/mail.smtp.password {value: MARKER} → 200 without "value"; GET settings shows set, source database;
    // no answer body, no log line of the run (capture of stderr) and no event holds MARKER; DELETE → removed true
}
#[test] fn an_env_secret_refuses_the_operator_write()     // FERROBASE_MAIL_SMTP_PASSWORD → 409 set_by_deployment (also DELETE); the CLI `config secret set` keeps working
#[test] fn a_secret_of_another_section_is_forbidden()     // secrets:mail holder on backup.s3.secretAccessKey → 403 before the body
#[test] fn a_secret_value_that_is_not_a_string_is_invalid() // {value: 5} → 400 invalid_request; 64 KiB + 1 → 400 invalid_value, no value in the message
```

- [ ] **Step 2: Run, see them fail.** `$E cargo nextest run -p ferrobase --test integration -E 'test(/^operator_settings_write::(a_secret|an_env_secret)/)'` — FAIL.
- [ ] **Step 3: Implement.** The body of a secret is read into `Zeroizing<String>`; the serde error text is never in the answer.
- [ ] **Step 4: Run, see them pass.** Step 2 command; `$E cargo nextest run -p ferrobase --test integration -E 'test(/^(operator_settings_write|config_secret_cli|shard_settings)::/)'` — PASS.
- [ ] **Step 5: Checks.** fmt; `$E cargo clippy -p ferrobase --all-targets -- -D warnings`; lib/bins clippy; rustdoc.
- [ ] **Step 6: Commit** `serve: operator writes of the secrets`.

---

### Task 10: `GET operator/settings`: writable, lock, stored, pending

**Files:**
- Modify: `crates/ferrobase/src/operator_http/settings_read.rs:25-64`, `crates/ferrobase/src/config_view.rs` (the start's ignored keys and `started_at` of Task 3)
- Test: `crates/ferrobase/tests/operator_settings_read.rs`
- Docs: README "Settings" part of "Operator functions for an app" (`README.md:1716-1722`): the new fields, the label "set by the deployment" for `lock: "deployment"`, `appliesAt: now` keys, sensitive keys.

**Interfaces:**
- Consumes: Task 3 `allow_entry`, `layers.stored_ignored` (ruling 30); Task 8 `needs`, `effective`; ruling 32 for a secret's `stored`.
- Produces: each entry `{key, value, secret, set, source, writable, lock, stored, pending, appliesAt}`.

- [ ] **Step 1: Write the failing tests:**

```rust
#[test] fn each_entry_has_the_write_fields() {
    // superuser: backup.keep (default) {writable:true, lock:null, stored:null, pending:false}; http.port and operator.permissions
    // not listed (no section: `operator` is not a section of `Section::parse`); auth.stepUpMinutes → {writable:false, lock:"notAllowed"};
    // api.tokenStepUp appliesAt "now"; a stored secret (PUT mail.smtp.password) → stored {value:null, updatedAt, updatedBy, ignored:false}
}
#[test] fn a_deployment_value_has_the_deployment_lock()     // --set backup.keep=3 → lock "deployment", writable false, source flag (carried label)
#[test] fn an_endpoint_key_is_locked_by_an_env_secret()     // FERROBASE_MAIL_SMTP_PASSWORD: mail.smtp.host lock "deployment"; mail.from lock null
#[test] fn a_stored_row_shows_its_value_and_pending() {
    // PUT backup.keep 9 → GET: value is the start value, stored {value:9, updatedAt, updatedBy:<id>, ignored:false}, pending true, source of the start
    // PUT upgrades.window → value is the new window at once, pending false, source database
}
#[test] fn an_ignored_row_is_marked()                      // the start of Task 3's bad section: stored.ignored true
#[test] fn a_sensitive_value_shows_only_to_a_writer()      // role [settings:mail] sees mail.smtp.host value null; [settings:mail, secrets:mail] sees it
#[tokio::test] async fn a_shard_org_shows_the_supervisor_lock()    // supervisor sets api.tokenStepUp → lock "supervisor"; every entry writable false
#[test] fn a_restart_secret_written_after_the_start_is_pending()   // the required secret pkg.fbtest.token of the Rust test package fbtest (`ferrobase-pkg-fbtest/src/lib.rs:116-122`) set through PUT → pending true; a non-required secret (mail.smtp.password) → pending false
```

- [ ] **Step 2: Run, see them fail.** `$E cargo nextest run -p ferrobase --test integration -E 'test(/^operator_settings_read::/)'` — FAIL (the new fields are absent).
- [ ] **Step 3: Implement** ruling 16. One read of the rows per request (`read_rows` is not used here: read on the reader of the database, `auth.database()`, a static `SELECT`).
- [ ] **Step 4: Run, see them pass.** Step 2 command; `$E cargo nextest run -p ferrobase --test integration -E 'test(/^(operator_settings_write|config_cli)::/)'` — PASS.
- [ ] **Step 5: Checks.** fmt; `$E cargo clippy -p ferrobase --all-targets -- -D warnings`; lib/bins clippy; rustdoc.
- [ ] **Step 6: Commit** `serve: the operator settings read shows what a screen can write`.

---

### Task 11: Operations: the system path of an automatic upgrade

**Files:**
- Modify: `crates/ferrobase/src/operation/request.rs` (`Actor::System` → `"system"` `:138-161`; `OpRequest` `:165-191` gets `keep_range: bool`, `expect_from: BTreeMap<String, String>`; every literal of `OpRequest` gets the two defaults), `crates/ferrobase/src/operation/npm.rs` (`plan_json` `:169-200`: with `keep_range`, `range` = `range_of(row)` of the asked package; ruling 17), `crates/ferrobase/src/operation/live.rs` (after `try_take` `:721`: the `expect_from` check → refusal `set_changed`; `pub(crate) async fn run_system(self: &Arc<Self>, kind: OpKind, request: SystemRequest) -> Result<Value, AuthError>`; `pub(crate) async fn wait_end(&self, id: &str) -> Result<OpRow, AuthError>` on `ends`), `crates/ferrobase/src/operation/fault.rs` (`swap-panic-early-upgrade`, ruling 23), `crates/ferrobase/src/operator_http/mod.rs` (`OperatorService::with_operations(Arc<Operations>)`; `OpRoute::TestSystemOp` behind `test-support`), `crates/ferrobase/src/operator_http/test_routes.rs` (`POST _test/system-op`), `crates/ferrobase/src/instance.rs:600-604` (`with_operations` when `operations` is `Some`; the seam answers `unavailable_here` with none)
- Test: `crates/ferrobase/tests/npm_live.rs` (new cases with the `FakeRegistry` of the file)

**Interfaces:**
- Produces: `pub(crate) struct SystemRequest { pub specs: Vec<String>, pub dry_run: bool, pub keep_range: bool, pub expect_from: BTreeMap<String, String> }` (no `allowDataLoss`, no grants: they are always off); `Operations::run_system` answers as `start` (`{operation, plan, state}` or `{refused}`); `Operations::wait_end`.

- [ ] **Step 1: Write the failing tests** (a test-support route `POST operator/_test/system-op {kind, specs, dryRun, keepRange, expectFrom}` that calls `run_system` and, for a real op, `wait_end`; behind `test-support` in `test_routes.rs`):

```rust
#[test] fn a_system_upgrade_keeps_the_stored_range() {
    // crm installed at 1.0.0 with range ^1; system upgrade crm@=1.1.0 keepRange → done; _packages source.range == "^1";
    // _package_ops.actor == "system"; a bare `ferrobase package upgrade crm --dry-run` afterwards still finds the next ^1 version when the registry adds 1.2.0
}
#[test] fn a_changed_installed_version_is_set_changed()   // expectFrom {crm: "0.9.0"} → {refused: {code: "set_changed"}}, no _package_ops row
#[test] fn a_system_dry_run_names_the_plan()             // dry run of crm@=1.1.0 → plan.packages[0].version "1.1.0"
#[test] fn the_upgrade_only_fault_spares_the_downgrade() // FERROBASE_TEST_OP_FAULT=swap-panic-early-upgrade: upgrade → done_with_errors swap_failed; system downgrade crm@1.0.0 keepRange → done, source.range still "^1" (ruling 17)
```

- [ ] **Step 2: Run, see them fail.** `$E cargo nextest run -p ferrobase --test integration -E 'test(/^npm_live::(a_system|a_changed|the_upgrade_only)/)'` — FAIL on the assertions (stub: `keep_range` ignored, no `expect_from` check).
- [ ] **Step 3: Implement** rulings 17-19, 23.
- [ ] **Step 4: Run, see them pass.** Step 2 command; `$E cargo nextest run -p ferrobase --test integration -E 'test(/^(npm_live|npm_ops|operation_live|operation_start|base_set|package_command)::/)'` — PASS.
- [ ] **Step 5: Checks.** fmt; workspace clippy (`OpRequest`, `Actor`); lib/bins clippy; rustdoc.
- [ ] **Step 6: Commit** `operation: a system path of an upgrade with exact versions and the stored range`.

---

### Task 12: The attempt: the state machine of one window

**Files:**
- Create: `crates/ferrobase/src/upgrades/mod.rs`, `crates/ferrobase/src/upgrades/attempt.rs`
- Modify: `crates/ferrobase/src/lib.rs` (`pub mod upgrades;`). Task 4 adds the `OPERATOR_EVENTS` entry `operator.packages.auto_upgrade` (keys `runId, reason`; `outcome` is a base key), so this task does not change the auth crate.
- Test: `crates/ferrobase/tests/upgrade_attempt.rs` (new; a fake `UpgradeOps` and a `TestClock`; a `Database` and a `TestAuth`-like auth from `ferrobase_auth::test_support` for the runs and the events)

**Interfaces:**
- Consumes: Task 6 record; Task 4 `Auth::operator_event`; PR 2 `RunBoard`; Task 2 `WindowAt`.
- Produces:
  - `pub trait UpgradeOps: Send + Sync { fn candidates(&self) -> BoxFuture<Result<Vec<Candidate>, OpsError>>; fn dry_upgrade(&self, name: &str) -> BoxFuture<Result<Option<String>, OpsError>>; fn dry_set(&self, specs: &[String]) -> BoxFuture<Result<(), OpsError>>; fn run_set(&self, specs: &[String], expect: BTreeMap<String, String>) -> BoxFuture<Result<String, OpsError>>; fn wait_end(&self, op: &str) -> BoxFuture<Result<OpEnd, OpsError>>; fn dry_downgrade(&self, specs: &[String]) -> BoxFuture<Result<(), OpsError>>; fn run_downgrade(&self, specs: &[String]) -> BoxFuture<Result<String, OpsError>>; }`.
  - `pub struct Candidate { pub name: String, pub version: String }`; `pub struct OpsError { pub code: String }` (`npm_fetch_failed`, `operation_running`, `seed_running`, a plan code, `not_an_upgrade`, `npm_no_version`, `npm_not_found`, `set_changed`); `pub struct OpEnd { pub state: OpState, pub code: Option<String>, pub backup_set: Option<String> }`.
  - `pub struct AttemptContext { pub database: Arc<Database>, pub auth: Arc<Auth>, pub board: Arc<RunBoard>, pub clock: Arc<dyn Clock>, pub result_job: Option<ResultJob>, pub installed: Arc<dyn Fn() -> BTreeSet<String> + Send + Sync> }`.
  - `pub async fn attempt(ctx: &AttemptContext, ops: &dyn UpgradeOps, window: (i64, i64)) -> Option<AttemptEnd>` (`None` when the window has its row, ruling 21) with `pub struct AttemptEnd { pub run: String, pub state: RunState, pub code: Option<String> }`; `pub const BUSY_RETRY_MS: i64 = 5 * 60 * 1000`; `pub const WAY_BACK_CODES: &[&str] = &["swap_failed"]`; `pub fn in_major(from: &str, to: &str) -> bool` (I7, also refuses a pre-release `to`).
  - `pub fn mark_at_start(ctx: &AttemptContext) -> Result<(), WriteError>` (ruling 22; the result of I8).

- [ ] **Step 1: Write the failing tests** (one per row of the outcome table, each asserting the run state and error, the set state, the event outcome and `wayBack`, and the job payload when `resultJob` is set):

```rust
#[tokio::test] async fn no_candidate_is_done_with_no_packages()
#[tokio::test] async fn a_set_that_failed_before_is_skipped()           // record failed → run done, result.skipped "set_failed_before", no run_set call
#[tokio::test] async fn a_refused_plan_marks_the_set_refused()         // dry_set Err(data_loss_needs_permission) → run failed code, set refused, event failed
#[tokio::test] async fn an_unreachable_registry_is_transient()         // dry_upgrade Err(npm_fetch_failed) → run failed npm_unreachable, no set row
#[tokio::test] async fn a_busy_server_is_tried_every_five_minutes_until_the_window_ends() {
    // run_set Err(operation_running) twice then Ok: clock.advance(BUSY_RETRY_MS) wakes each try (wait on the sleep gauge);
    // a window that ends before the third try → run failed window_closed, no set row
}
#[tokio::test] async fn a_changed_set_is_set_changed()                  // run_set Err(set_changed) → run failed set_changed, set row removed (not a failed set)
#[tokio::test] async fn a_done_op_marks_the_set_done()                  // result {packages:[{name, from, to}], operation, wayBack:null}
#[tokio::test] async fn a_failed_op_needs_no_way_back()                 // OpEnd failed migrate → set failed, wayBack {kind:"notNeeded"}
#[tokio::test] async fn a_swap_failure_downgrades()                     // done_with_errors swap_failed, downgrade done → run done_with_errors, wayBack {kind:"downgraded", operation}
#[tokio::test] async fn a_refused_downgrade_is_manual()                 // dry_downgrade Err(down_needs_permission) → run failed, wayBack {kind:"manual", code, preMigrationSet}
#[tokio::test] async fn another_done_with_errors_runs_no_way_back()     // code release_failed → set done, run done_with_errors, wayBack {kind:"notRun", code}
#[tokio::test] async fn a_major_move_is_left_out()                      // candidate 1.0.0 → 2.0.0 and 0.1.0 → 0.2.0 and → 1.1.0-beta.1: left out with reason "major"; others go on
#[tokio::test] async fn a_package_with_no_version_is_left_out()         // npm_not_found on one, the other upgrades
#[tokio::test] async fn a_window_with_its_row_runs_no_attempt()        // window row present → None; no run row
#[tokio::test] async fn a_busy_dry_run_is_tried_again()               // dry_upgrade Err(operation_running) once, then Ok → one run; no set row is written before the dry runs end (ruling 34)
#[tokio::test] async fn the_start_marks_an_attempting_set() {
    // set attempting with run R (running, links.package_op with backup {set:"S"}) → mark_at_start: set failed, R interrupted,
    // result.wayBack {kind:"manual", preMigrationSet:"S"}, event failed, job enqueued
}
#[tokio::test] async fn a_job_of_a_package_that_is_not_installed_is_not_enqueued()  // one warn auto_upgrade_job_skipped, no _jobs row
#[test] fn in_major_is_the_semver_rule()   // 1.2→1.9 true, 1→2 false, 0.1.0→0.1.5 true, 0.1→0.2 false, 0.0.1→0.0.2 false, →pre-release false
```

- [ ] **Step 2: Run, see them fail.** `$E cargo nextest run -p ferrobase --test integration -E 'test(/^upgrade_attempt::/)'` — FAIL (stub `attempt` gives a `done` run with no result).
- [ ] **Step 3: Implement** rulings 20-22, 25, 26, spec 6 steps 1-5, I6-I9 and the outcome table. The `window:` row is written before step 1 (`attempting`), set to `done` at every end. The `attempting` set row commits before `run_set`. A busy retry waits `ctx.clock.sleep_until(min(now + BUSY_RETRY_MS, window_end))`. No lock across an `.await`. The run: `RunBoard::begin(NewRun {group: "packages", function: "auto_upgrade", actor: "system", credential: System, state: Running, links: RunLinks::default()})`, `change` with `links.package_op` after `run_set`.
- [ ] **Step 4: Run, see them pass.** Step 2 command; `$E cargo test -p ferrobase-auth --test integration -- whole:: events_read::`; `$E cargo nextest run -p ferrobase --test integration -E 'test(/^operator_runs::/)'` — PASS.
- [ ] **Step 5: Checks.** fmt; workspace clippy; lib/bins clippy (`attempt`, `mark_at_start` and `UpgradeOps` are `pub` items of the `pub mod upgrades` of the lib crate, so they are not dead code before Task 13 calls them); rustdoc.
- [ ] **Step 6: Commit** `serve: the attempt of an automatic upgrade in one window`.

---

### Task 13: The scheduler of `serve` and the real attempt

**Files:**
- Create: `crates/ferrobase/src/upgrades/ops.rs` (`OperationsOps`: `UpgradeOps` over `Operations` and the database; candidates from `_packages` origin `operator` with an npm source)
- Modify: `crates/ferrobase/src/upgrades/mod.rs` (`pub struct Scheduler`, `pub fn start(…) -> Scheduler`, the signature of Interfaces; the instance decides where it runs), `crates/ferrobase/src/instance.rs` (only for `Embedding::Standalone` with no `prebuilt`, no `harness` and `operations` `Some`: start the scheduler on `files_clock`, a `subscribe()` of the `Arc<watch::Sender>` of Task 8 and the `Operations`; else, with `upgrades.auto = on`, one `warn` line `auto_upgrades_not_here` with the reason; `RunBoard::new()` and `upgrades::mark_at_start` before `mark_at_start` `:379-380`, ruling 22; the scheduler task ends at the close), `crates/ferrobase/src/dev/session.rs` (the `dev` start: with `upgrades.auto = on`, the same warn line, ruling 27), `crates/ferrobase/src/operator_http/test_routes.rs` (`POST _test/auto-upgrade {windowStart, windowEnd}`, ruling 23)
- Test: `crates/ferrobase/tests/upgrade_scheduler.rs` (new; the `FakeRegistry` and the `ops` fixture of `npm_live.rs`, moved to a `common` helper if both files need them)
- Docs: README "Packages: operations": a part **Automatic upgrades** (when it runs and where not, one attempt per window, the steps, the outcomes table, the way back and its limits, the set record, the result job payload, the event); README "Operator functions for an app": the run of `fn: auto_upgrade`.

**Interfaces:**
- Consumes: Tasks 2, 6, 8 (`watch`), 11, 12.
- Produces: `pub fn start(ctx: AttemptContext, ops: Arc<dyn UpgradeOps>, settings: watch::Receiver<UpgradeSettings>) -> Scheduler` (`Scheduler` aborts its task on drop; `pub fn sleeping(&self) -> watch::Receiver<Option<i64>>` gives the time it waits for, for tests).

- [ ] **Step 1: Write the failing tests:**

```rust
#[tokio::test] async fn the_scheduler_waits_for_the_window_and_runs_one_attempt() {
    // TestClock 12:00 UTC, window 03:00-05:00, auto on, a fake ops: sleeping == next 03:00; advance → one attempt; advance in the
    // window → no second attempt; advance to the next day 03:00 → a second attempt
}
#[tokio::test] async fn a_start_inside_a_window_runs_its_attempt_at_once()  // clock 03:30 and no window row → one attempt; with the row → none
#[tokio::test] async fn a_change_of_the_settings_wakes_the_scheduler()       // auto off → no sleep; send auto on → sleeping set; a new window → sleeping changes
#[tokio::test] async fn an_off_on_toggle_does_not_repeat_a_window()           // attempt, off, on inside the same window → no second attempt (I8)
#[test] fn an_automatic_upgrade_keeps_the_stored_range() {   // Review Focus 5, process test
    // serve of the ops fixture with crm@1.0.0 (range ^1) and the fake registry at 1.1.0 and 2.0.0: POST _test/auto-upgrade with a window
    // around now → run done, result packages [{name:"crm", from:"1.0.0", to:"1.1.0"}], source.range "^1", op actor "system"
}
#[test] fn a_swap_failure_goes_back_to_the_old_set()   // FERROBASE_TEST_OP_FAULT=swap-panic-early-upgrade → run done_with_errors, wayBack downgraded, crm 1.0.0 serves
#[test] fn a_refused_plan_applies_nothing()            // a minor version that asks a capability (a FakeVersion of this test, as calendar 2.0.0 of npm_live.rs asks `fetch`) needs a grant → run failed with the plan code, set refused; a second attempt → skipped
#[test] fn a_crash_in_an_attempt_is_never_retried() {  // Review Focus 4
    // FERROBASE_TEST_OP_FAULT=kill-after-commit: the process aborts; serve again → set failed, run interrupted, wayBack manual with
    // preMigrationSet = the backup of the op row; POST _test/auto-upgrade for a new window → skipped "set_failed_before"
}
#[test] fn the_scheduler_does_not_run_where_it_must_not()  // `ferrobase dev` and `serve --prebuilt` with upgrades.auto on: one warn auto_upgrades_not_here
#[test] fn the_result_job_gets_the_payload()               // upgrades.resultJob=crm.upgraded: one _jobs row of crm named upgraded with {runId, state, code, packages, wayBack}
```

- [ ] **Step 2: Run, see them fail.** `$E cargo nextest run -p ferrobase --test integration -E 'test(/^upgrade_scheduler::/)'` — FAIL (stub scheduler sleeps forever: the tests fail on `sleeping` under `HANG_GUARD`, and the route answers 404).
- [ ] **Step 3: Implement** rulings 21-24. The loop: read `settings.borrow().clone()`; `auto` off → wait on `changed()`; else `window_at(clock.now_ms())`: `Inside` with no `window:` row → `attempt`; else `select!` on `clock.sleep_until(next_start)` and `changed()`. A storage error reading the record → one `error` line, then wait for the next window.
- [ ] **Step 4: Run, see them pass.** Step 2 command; `$E cargo nextest run -p ferrobase --test integration -E 'test(/^(npm_live|instance|shard_open|serve|dev_command|test_server|operator_runs|readme)::/)'` — PASS.
- [ ] **Step 5: Checks.** fmt; workspace clippy; lib/bins clippy; rustdoc.
- [ ] **Step 6: Commit** `serve: upgrades of operator packages on a schedule`.

---

### Task 14: The client: settings writes, locks and error codes

**Files:**
- Modify: `client/src/operator.ts` (`OperatorSetting` `:105-114`: `lock: SettingLock`, `stored: StoredSetting | null`, `pending: boolean`; new `SettingLock = null | 'deployment' | 'supervisor' | 'notAllowed'`; `Operator` gains `setSetting`, `removeSetting`, `setRequireMfa`; `SETTING_ERRORS: ReadonlySet<string>` = `unknown_setting`, `setting_not_writable`, `set_by_deployment`, `settings_supervised`, `shard_level_key`, `package_ops_supervised`, `invalid_value`; the run types name `fn: 'auto_upgrade'` results as `AutoUpgradeResult`), `client/README.md` (one line that points to the README part "Operator functions for an app"), `README.md` ("The client" part: one example of the TinyCld setup question)
- Test: `client/tests/operator.test.ts`

**Interfaces:**
- Produces (TS):
  ```ts
  export type SettingLock = null | 'deployment' | 'supervisor' | 'notAllowed'
  export interface StoredSetting { readonly value: unknown; readonly updatedAt: number; readonly updatedBy: string | null; readonly ignored: boolean }
  export interface SettingWritten { readonly key: string; readonly value?: unknown; readonly source: OperatorSetting['source']; readonly appliesAt: 'now' | 'restart'; readonly pending: boolean; readonly dryRun: boolean }
  export interface SettingRemoved extends Omit<SettingWritten, 'value'> { readonly removed: boolean }
  export interface AutoUpgradeResult { readonly packages: readonly { name: string; from: string; to: string }[]; readonly operation: string | null; readonly wayBack: WayBack | null; readonly skipped?: 'set_failed_before' }
  export type WayBack = { kind: 'notNeeded' } | { kind: 'downgraded'; operation: string } | { kind: 'manual'; code?: string; preMigrationSet: string | null } | { kind: 'notRun'; code: string }
  setSetting(key: string, value: unknown, options?: { dryRun?: boolean }): Promise<SettingWritten>
  removeSetting(key: string, options?: { dryRun?: boolean }): Promise<SettingRemoved>
  setRequireMfa(on: boolean, options?: { dryRun?: boolean }): Promise<{ readonly requireMfa: boolean; readonly dryRun: boolean }>
  ```
  The key is one URL-encoded path segment.

- [ ] **Step 1: Write the failing tests** (`startAuthServer` with `auth.roles=owner,member`):

```ts
it('a superuser writes and removes a setting', ...)      // after auth.reauth: setSetting('backup.keep', 9) → source 'database', pending true; settings() entry stored.value 9; removeSetting → removed true
it('a dry run changes nothing', ...)                     // setSetting('upgrades.auto', 'on', { dryRun: true }) → dryRun true; settings() value still 'off'
it('a deployment value is set_by_deployment', ...)       // server with --set backup.keep=3: codeOf(setSetting('backup.keep', 9)) === 'set_by_deployment'; entry lock === 'deployment'
it('an unknown key is unknown_setting', ...)             // and 'operator.permissions' → 'setting_not_writable'
it('the setup question turns automatic upgrades on', ...) // setSetting('upgrades.auto','on'), ('upgrades.window','02:00-04:00'), ('upgrades.timeZone','Europe/Berlin') → appliesAt 'now'
it('requireMfa is written', ...)                         // setRequireMfa(true) → { requireMfa: true }; mfa() → true
```
and type checks (`// @ts-expect-error` on `entry.lock = null` and on `setRequireMfa('yes')`).

- [ ] **Step 2: Run, see them fail.** First the types and stubs that resolve wrong values (`setSetting` → `{}`), so the file loads. The client command of Global Constraints with `tests/operator.test.ts` — FAIL on the `expect`s.
- [ ] **Step 3: Implement** with the private `request` of `createOperator` (`PUT` with a JSON body, `DELETE` with `?dryRun=`), the shape checks, `FerrobaseError` for an error answer.
- [ ] **Step 4: Run, see them pass.** Step 2 command; then `pnpm exec tsc --noEmit` and `pnpm exec vitest run tests/auth-admin.test.ts tests/readme-rules.test.ts` (same env) — PASS.
- [ ] **Step 5: Checks.** `tsc --noEmit` (Step 4) and `$E cargo fmt --all --check`; `$E cargo nextest run -p ferrobase --test integration -E 'test(/^readme::/)'` (the README).
- [ ] **Step 6: Commit** `client: operator writes of settings, secrets and requireMfa`.

---

## Self-review notes

- Spec coverage: section 1 (Tasks 1, 3; order test Task 1; ignored rows Task 3; GET `stored.ignored` Task 10); section 2 (Task 3 `the_allowlist_is_spec_2`; checks ruling 5; never-writable list Task 8 `the_refusals_come_in_their_order`); section 3 routes and errors (Tasks 7-10), M11 (Task 7), client (Task 14); section 4 (needs ruling 9, step-up Task 8, `api.tokenStepUp` Tasks 4, 8, secrets Tasks 5, 9, MFA Tasks 5, 7); section 5 events (Tasks 4, 5, 12); section 6 (Tasks 2, 6, 11-13); section 7 checklist above; section 9: C1 (Tasks 8, 10), I1 (Tasks 3, 8), I2 (Task 3), I3 (Tasks 8-10, 13), I4 (Task 3), I5 (Tasks 4, 8), I6 (Task 11), I7 (Task 12), I8 (Tasks 6, 12, 13), I9 (Task 12), I10 (Tasks 4, 8), I11 (Task 8), I12 (Tasks 4, 10); minor fixes: transient codes (ruling 20, Task 12), busy retry (Task 12), supervisor lock (Task 10), secret path (Tasks 5, 9), uninstall (Task 6), set record trim (Task 6), DST (Task 2), body/query/path rules (Task 8), `OPERATOR_EVENTS` (Task 4), outcomes (Task 12).
- Carried PR 2 items: step-up twin and precedence refusal with its twin (Task 8), the label (Task 10), M11 (Task 7); the shard twin stays as PR 2 left it (ruling 28).
- Names used across tasks: `WriteNeed`/`need_holds` (Task 4 → 5, 7, 8), `allow_entry`/`check_section`/`raw_of` (Task 3 → 8, 10), `needs`/`effective` (Task 8 → 10), `ops::operator_mfa_set` (Task 5 → 7), `SystemRequest`/`run_system`/`wait_end` (Task 11 → 13), `UpgradeOps`/`attempt`/`AttemptContext` (Task 12 → 13), `UpgradeSettings`/`WindowAt` (Task 2 → 8, 12, 13).
- Dead code in `cargo clippy --workspace --lib --bins`: the gate gets its product caller (`PUT mfa`) in its own task (Task 7); the upgrade module is `pub` (Task 12); `stored_settings` and `upgrade_settings` have start callers in their own tasks.
