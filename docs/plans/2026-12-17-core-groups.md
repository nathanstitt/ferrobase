# Core Groups (the Core Collections `groups` and `group_members`) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Each app gets user groups as a core feature. Two core collections, `groups` and `group_members`, sync to each signed-in user who is not a guest; only a manager (a user whose role is in the setting `auth.managerRoles`) writes them. A user who is deleted leaves each group, and a group that is deleted loses its members. A package names the collections in its relations and tests membership in a rule with a subquery on `group_members`. A per-instance commit watch, `Database::commit_wake`, wakes a reader at each commit, so that the `follow()` handle of mail-1b reacts to a write of a group at once.

**Architecture:** The core schema (`client/src/schema.ts`, `core`) gets `groups` (`name`, `description`) and `group_members` (`group`, `user`) with their rules and indexes. The generator writes the core migration `0005_groups.sql`; dav-1a's migration is `0006_app_passwords.sql`, after it (built order: core-groups merged first, and the rebase of dav-1a renumbered its migration). The length rule of a name (1 to 100 characters) is the auth trigger `groups_name_check`, because the schema has no length option; its `RAISE(ABORT, 'group_name_length')` becomes `WriteError::InvalidRow`. The package names `group` and `groups` are reserved, because a package `group` would own the table `group_members`. `ferrobase-data` gets `Database::commit_wake()`, a `tokio::sync::watch` of the newest commit number, sent in `publish` after the commit, as `job_wake`. The test package `fbtest` gets a collection `shared` with a relation to `groups` and a read rule on `group_members`.

**Tech Stack:** Rust (edition 2024, workspace `rust-version` 1.97, toolchain 1.100.1), `rusqlite`, tokio, TypeScript (`client/src/schema.ts`). No new crate.

**Spec:** `docs/specs/2026-12-17-mail-package-design.md` (approved 2026-12-17): sections 5.1 (owner answer 4), 8.4 (the `follow()` row), 8.6 (all), 29 (row core-groups), 30 (rulings 10, 11), 34. This plan cites the built code at `6a95f738` (`origin/main`). "Fact A<n>" is a line of "Facts of the built code"; "B<n>" is a line of "Facts to verify". The models of form: `docs/plans/2026-12-17-dav-1a.md` (branch `dav-design`) and `docs/plans/2026-12-17-sync-2d-1-rpc.md` (branch `sync-2d-design`).

## Rulings of this plan

Format: `Ruling: <what> — <why> — <cost if wrong>`. The rulings of the spec apply. Where this plan differs from the spec text, section 34 of the spec records it (Task 5).

1. Ruling: core-groups works on the branch `core-groups` in `/Users/nas/code/ferrobase-core-groups`, made from `origin/main` (`6a95f738`). It merges after dav-1a, because its migration is `0006` and the generator test reads each file before it (fact A3) — spec section 29 ("dav-1a (migration order)") — when dav-1a is late, core-groups waits for it or renames its file to `0005` and dav-1a renames at its rebase.
2. Ruling (controller, 2026-12-17): the write rules (`create`, `update`, `delete`) are `inList(user.role, [MANAGER_ROLES_MARKER])`, the form of `userOrManager` (fact A7). The server puts the roles of `auth.managerRoles` in place of the marker at start (fact A7), so an app with other role names can manage groups. The default of `auth.managerRoles` is empty (fact A6), not `owner` and `admin`: with the default, the list is `[]` and no user writes groups through sync. TinyCld sets `managerRoles: ["owner", "admin"]` (auth-1c spec), which gives spec 8.6's "an admin (`owner` or `admin` role)". This part does not change the default of the setting, because the setting also gives the read of the private fields of `users` — spec 8.6 — an app that keeps the default cannot write groups through sync until it sets `auth.managerRoles`; its server code writes them with full authority.
3. Ruling: the read rule of both collections is `ne(user.role, 'guest')` (a signed-in user whose role is not `guest`) — spec 8.6 — an app with another name for a guest role shows groups to its guests.
4. Ruling: the length rule of `name` (1 to 100 characters, SQLite `length()` of the text, which counts characters) is the auth trigger `groups_name_check` (`BEFORE INSERT ON groups` and `BEFORE UPDATE OF name ON groups`, `SELECT RAISE(ABORT, 'group_name_length') WHERE length(NEW.name) NOT BETWEEN 1 AND 100`), listed in `TRIGGERS` and `PRIVATE_OBJECTS` of `ferrobase-auth/src/schema.rs` (fact A8) — the schema builder has no length option (fact A2), and a new option changes the compiled format of each app — the rule is in the database, not in the compiled schema, so a client sees it only as the error `invalid_row`.
5. Ruling: `sqlite_error` (fact A10) maps a `SQLITE_CONSTRAINT_TRIGGER` whose message is exactly `group_name_length` to `WriteError::InvalidRow` (code `invalid_row`), through a fixed list `CHECK_TRIGGER_MESSAGES: &[&str]` in `ferrobase-data`. Each other trigger refusal keeps its mapping — `last_superuser` is a string check in `ops.rs` (fact A9), the model of a named refusal — one more list to keep with the trigger.
6. Ruling: `name` is unique with the binary comparison of SQLite (case-sensitive): `Team` and `team` are two groups — the schema builder has `unique: true` with no collation (fact A2) — an admin can make two groups whose names differ in case only.
7. Ruling: the indexes are `name` unique, (`group`, `user`) unique, and `user` — spec 8.6 — none.
8. Ruling: the package names `group` and `groups` are added to `RESERVED_PACKAGE_NAMES` (sorted, fact A11), and `groups` and `group_members` need no row in `NAMED_CORE_TABLES` when the test R1 (each core table word is reserved, fact A12) passes with the two names — a package `group` would make the table `group_members` — none.
9. Ruling: the split of `follow()`. core-groups gives `Database::commit_wake() -> watch::Receiver<u64>`: the value is the `_meta.seq` of the newest commit that published changes; a rolled-back write does not change it. It is a field of the `Database` (`Arc<watch::Sender<u64>>`), as the job wake (fact A13). mail-1b builds `PackageContext::follow(after)` on it — spec 29 puts "`follow()` of these two collections" in core-groups and the handle in mail-1b; the core part that both need is the wake and the proof that a group write is captured — one more watch for each database.
10. Ruling: the wake sends after `on_commit` returned, in `publish` (fact A13), with `send_replace(seq)`. A receiver that wakes reads the database: the commit is durable at that time — the hub gets the commit first, so a reader never sees a number that the database does not have yet — none.
11. Ruling: the fbtest collection `shared` (`group`: relation `groups`, `onDelete: cascade`; `title`: text) has the read rule `exists(core.group_members, (m) => and(eq(m.group, row.group), eq(m.user, user.id)))` and the write rules `null`; its migration is `crates/ferrobase-pkg-fbtest/migrations/0003_shared.sql` from the generator — spec 8.6 ("a rule of `fbtest` that reads `group_members`") — a test-only collection in each test app that installs `fbtest`.
12. Ruling: no control op and no CLI command for groups in this part. An admin writes groups through sync; server code writes them with full authority — spec 8.6 lists none — an operator with no admin user cannot make a group from the command line.

### Owner questions

None open.

## Global Constraints

- Work in `/Users/nas/code/ferrobase-core-groups` on the branch `core-groups` (ruling 1). Use absolute paths. Never write in `/Users/nas/code/tinycld`, `/Users/nas/code/ferrobase` or another worktree. Start no container.
- Edit files only with the Edit and Write tools, or `cargo fmt`. The generated migrations come from the bless mode of `crates/ferrobase/tests/core.rs` and of the fbtest schema test (`FERROBASE_BLESS=1` on that one test command, fact A3).
- Each Cargo command has the environment of the project: `CARGO_HOME=$HOME/code/vendor/cargo CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_PROFILE_TEST_DEBUG=line-tables-only cargo …`. Do not set `RUSTFLAGS`. No task uses the network and no task adds a crate.
- **Test first, with the red on an assertion.** Each task writes its failing tests and runs them. The expected failure is an assertion that fails, not only a compile error: a new name first gets a body that gives a wrong answer, the assertion fails, then the code is written. `todo!()` is not permitted. **Each refusal path is mutation-checked:** the implementer removes the check, runs its test, sees it fail on the assertion, and puts the check back (the commit body names each check so tested).
- **Test rules, for each task.** No test sleeps. No test polls with a deadline. No test asserts an upper bound on elapsed time. The one permitted time bound is `HANG_GUARD` (60 s, on a failure path only). A test waits on an event (a watch, a channel, a commit). No fixed port: each server binds port 0. No random test input. No real network. No test sets an env variable of its own process.
- **Private directories and files in tests.** Data and app directories are `tempfile::tempdir()` with mode 0700 set by the test; a configuration file has mode 0600.
- A check that passes because a step did not run is a failed check. A test that reads a list asserts that it is not empty. A test of "X is refused" has a twin that sees X pass.
- A failing check is fixed at its root cause. Never get a pass by a second run, a larger time bound, a serial run or a skip. Do not ask if a failure is older than the task.
- No `unwrap()`, no `expect()`, no `unreachable!()` and no `#[allow]` on a production path. No `unsafe`. Each public item has a doc comment. A lock that can be poisoned is taken with `unwrap_or_else(PoisonError::into_inner)`.
- **SQL text is never built from a variable, also in tests.** Each statement is a static text with bound values.
- **No new process-wide state.** The commit watch is a field of `Database`.
- **Never skip a spec feature.** A spec item that this plan cannot do is reported to the controller; it is not left out.
- **Partial stages compile.** Each task ends with the workspace building and every test target compiling.
- **Each new core table** is checked by the tests of `crates/ferrobase/tests/reserved_names.rs` (fact A12).
- **Known-breakable files.** Each task names, in its step "Run", the existing test files that its change can turn red, and fixes each.
- No backward compatibility and no upgrade path: the product is not live.
- **The last commands of each task, and each must pass:** `cargo test` for the crates and test targets that the task touched (named in its step "Run"); `CARGO_HOME=$HOME/code/vendor/cargo cargo fmt --all --check`; `cargo clippy --workspace --all-targets -- -D warnings`; `cargo clippy --workspace --all-targets --features ferrobase/test-support,ferrobase-auth/test-support,ferrobase-backup/test-support,ferrobase-build/test-support,ferrobase-config/test-support,ferrobase-data/test-support,ferrobase-js/test-support,ferrobase-log/test-support,ferrobase-mail/test-support,ferrobase-packages/test-support,ferrobase-push/test-support,ferrobase-react-compiler/test-support,ferrobase-s3/test-support,ferrobase-sync/test-support,ferrobase-tls/test-support -- -D warnings`; `CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --lib --bins -- -D warnings`; `CARGO_BUILD_WARNINGS=deny cargo test --workspace --no-run`. A task that changes `client/` also runs `pnpm --dir client exec tsc --noEmit` and the vitest files that it names.
- **Full suites only at the end of the plan** (Task 5), run by the controller on the Linux machine.
- Documents, comments, messages and commit messages use ASD-STE100 Simplified Technical English.
- A commit message names no AI tool. One commit for each task at least. Do not push. An implementer dispatches no subagent and deletes each scratch directory that it makes.
- **Security review.** A task marked **[Security]** is reviewed on the strongest model after the task and before the next task starts. The commit body lists each rule check with the test that holds it.

## Review Focus

1. **A member who writes a group, a guest who reads one, and a manager who writes one, through sync, in an app whose manager role is not named `owner` or `admin`, and in an app that keeps the empty default of `auth.managerRoles`.** The member's insert, update and delete of `groups` and `group_members` are `rule_denied`; the guest's snapshot of each is empty; the manager's writes pass and reach a member's socket as a commit; an `owner` or `admin` that is not a manager is `rule_denied`; with the empty default each role is `rule_denied`. [Task 1: G2, G3]
2. **A user who is deleted while in two groups, and a group that is deleted with three members.** Each membership row goes in the same commit, each subscribed client gets the deletes, and no orphan row stays. [Task 1: G4]
3. **A name of 0, 1, 100 and 101 characters, through sync and through full authority.** 0 and 101 are `invalid_row` with no row changed; 1 and 100 pass; an update of `description` only does not run the check. [Task 2: N1, N2]
4. **A row of `fbtest/shared` in group A, read by a member of A, by a member of B only, and by A's member after the admin removes the membership.** The first sees it, the second does not, the third gets a delete of the row in its subscription. [Task 4: F1, F2]
5. **A reader that waits on `commit_wake` while a group write commits and while another write rolls back.** The wake moves to the commit's `seq` after the commit is durable, and does not move for the rollback. [Task 3: W1, W2]

## File Map

| Task | Creates | Modifies |
|---|---|---|
| 1 | `crates/ferrobase/core/migrations/0006_groups.sql` (generated) | `client/src/schema.ts` (`core`), `crates/ferrobase/core/schema.compiled.json`, `crates/ferrobase/src/core_package.rs` (`MIGRATIONS`), `crates/ferrobase-sync/src/test_support.rs` (`CORE_SCHEMA`), `crates/ferrobase-data/src/names.rs`, `crates/ferrobase/tests/core.rs`, `crates/ferrobase/tests/reserved_names.rs` |
| 2 | `crates/ferrobase-auth/tests/groups.rs` | `crates/ferrobase-auth/src/schema.rs` (`TRIGGERS`, `PRIVATE_OBJECTS`, `AUTH_GUARD.triggers` if B2 asks), `crates/ferrobase-data/src/database.rs` (`sqlite_error`) |
| 3 | `crates/ferrobase-data/tests/commit_wake.rs` | `crates/ferrobase-data/src/database.rs` (`publish`, `Database::commit_wake`) |
| 4 | `crates/ferrobase-pkg-fbtest/migrations/0003_shared.sql` (generated), `crates/ferrobase/tests/rust_groups.rs` | `crates/ferrobase-pkg-fbtest/{schema.ts,schema.compiled.json,src/lib.rs}` (one entry in `migrations`) |
| 5 | — | `README.md` (part "Rules" and the core collections), `client/README.md`, `docs/specs/2026-12-17-mail-package-design.md` (section 34), this plan (the answers of B1-B4) |

## Where the parts meet

- **dav-1a** (`/Users/nas/code/ferrobase-dav`, plan `docs/plans/2026-12-17-dav-1a.md`) adds the core collection `app_passwords` and `0006_app_passwords.sql`; `MIGRATIONS` becomes 6 entries. core-groups adds its entry `0005_groups.sql` (5) and its collections in `core`, in `schema.compiled.json` and in `CORE_SCHEMA`. Built order: core-groups merged first, and the rebase of dav-1a renumbered its migration (this line first said that dav-1a merges first, ruling 1).
- **dav-1b** changes `database.rs` in `WriteCommand`, `apply`, `write_batch`, `Feed`, `trim` and the core DDL; core-groups changes `publish` and adds one field and one `pub fn` beside `job_wake`. An adjacent-line merge.
- **mail-1b** consumes `Database::commit_wake` and the capture of the group collections (Task 3).
- **fbtest:** dav-1a (`src/basic.rs`), dav-1b (`src/data.rs`) and 2d-1 (`src/rpc.rs`) add modules and routes to `crates/ferrobase-pkg-fbtest/src/lib.rs`; core-groups changes only `schema.ts`, the compiled schema and `migrations` of the decl. A part that also adds an fbtest migration takes the next number at its rebase (mail-1b takes `0004`).
- **4e** (`/Users/nas/code/ferrobase-4e`, not merged) changes `crates/ferrobase/tests/reserved_names.rs`. An adjacent-line merge.

## Names that the tasks share

| Name | Defined in | Used in |
|---|---|---|
| the core collections `groups` (`name`, `description`) and `group_members` (`group`, `user`), `0006_groups.sql`, the reserved names `group` and `groups` | Task 1 | 2-5, mail-1b, mail-2 |
| the trigger `groups_name_check`, the message `group_name_length`, `CHECK_TRIGGER_MESSAGES` | Task 2 | 5 |
| `Database::commit_wake` | Task 3 | 4, mail-1b |
| the fbtest collection `shared`, `0003_shared.sql` | Task 4 | mail-1b |

## Facts of the built code

Checked at `6a95f738` on 2026-12-17. A fact that turns out different is not a reason to guess: the implementer writes the difference below the item and reports the tasks that it changes.

- **A1.** `client/src/schema.ts`: `core` (:1256-1296) has an explicit type annotation (`readonly users: CollectionDefinition<…>`); `coreSchema = defineSchema(core)` (:1302). `exists(other, cond)` (~:227) works on a core collection (`exists(core.users, (u) => eq(u.id, user.id))`). `relation(target, { onDelete, required })` resolves a name to this schema, else to core. `MANAGER_ROLES_MARKER = '$managerRoles'` and `userOrManager`.
- **A2.** `text()` has no length option. Indexes are `indexes: [{ fields, unique }]` or `unique: true` on a field.
- **A3.** `crates/ferrobase/core/schema.ts` exports `coreSchema`; `crates/ferrobase/core/schema.compiled.json` is `formatVersion` 6. `crates/ferrobase/src/core_package.rs`: `COMPILED_SCHEMA`, `MIGRATIONS: [(&str, &str); 4]` (`0001_users`, `0002_role`, `0003_seq`, `0004_users_auth`), `fill_manager_roles` (the marker only as the one item of `{"_user":{"role":{"_in":[..]}}}`). `crates/ferrobase/tests/core.rs`: `bless()` (:21), `core_schema_ts_evaluates_to_the_checked_in_compiled_schema` (:42), `person(name, role)` (:168), `visible_fields` (:173), `users_field_rules` (:186), `users_not_writable` (:217), `the_last_core_migration_is_what_the_generator_gives_from_the_files_before_it` (:278), `the_core_migrations_make_the_tables_that_the_core_schema_wants` (:313), a comparison with `CORE_SCHEMA` (:342-).
- **A4.** `crates/ferrobase-sync/src/test_support.rs:1114` holds `CORE_SCHEMA` (literal JSON).
- **A5.** `crates/ferrobase-data/src/schema.rs:995` resolves `core/<x>` references: a package relation to a core collection works with no new code.
- **A6.** `crates/ferrobase-auth/src/settings.rs:237-238`: `auth.roles` (default `member`) and `auth.managerRoles` (default empty); `role_rank` (:308).
- **A7.** `client/src/schema.ts:1235` `MANAGER_ROLES_MARKER = '$managerRoles'`; `userOrManager` (:1238) is `or(eq(row.id, user.id), inList(user.role, [MANAGER_ROLES_MARKER]))`. `crates/ferrobase/src/core_package.rs:47` `fill_manager_roles` replaces each `_user.role._in` that is exactly `[marker]` by the roles of `auth.managerRoles` (an empty setting gives `[]`), refuses the marker in any other place, and refuses a core schema with no marker. `crates/ferrobase/src/app.rs:582`: a change of `auth.managerRoles` gives a new schema version.
- **A8.** `crates/ferrobase-auth/src/schema.rs`: `TRIGGERS` (each text fixed; `install` makes a missing or changed one again), `PRIVATE_OBJECTS`, `AUTH_GUARD.triggers`; the triggers `users_last_superuser_update` and `users_last_superuser_delete` with `RAISE(ABORT, 'last_superuser')`.
- **A9.** `crates/ferrobase-auth/src/ops.rs:128-135` maps the message `last_superuser` by a string check.
- **A10.** `crates/ferrobase-data/src/database.rs`: `sqlite_error` (~:1432): `SQLITE_CONSTRAINT_TRIGGER` on an insert or an update falls to `Storage`; `NOTNULL` and `CHECK` give `InvalidRow` (code `invalid_row`).
- **A11.** `crates/ferrobase-data/src/names.rs:119-169` `RESERVED_PACKAGE_NAMES` (sorted) has no `group` and no `groups`.
- **A12.** `crates/ferrobase/tests/reserved_names.rs`: `NAMED_CORE_TABLES` (the `_` tables), `each_core_table_word_is_reserved` (:45), `each_named_core_table_word_is_reserved` (:107), `each_served_core_table_is_named` (:117), `each_core_api_segment_is_reserved` (:128).
- **A13.** `crates/ferrobase-data/src/database.rs`: `Commit { seq, changes, origin, generation }` (:134); `Options::on_commit: Box<dyn Fn(Arc<Commit>) + Send>` (:246); `publish(capture, feed, schema, on_commit, (seq, generation), origin)` (:3727); the job wake: the field `wake: Arc<watch::Sender<u64>>` (:3358), `Tools::wake` (:1849-1850), `writer_loop(…, wake, side)` (:3765-3773), `Database::job_wake` (:5608). `Database::seq` (:7260), `horizon` (:7294). `crates/ferrobase/src/backend.rs:776-790` sends `on_commit` to the hub, then to the after listener.
- **A14.** `crates/ferrobase-pkg-fbtest/`: `schema.ts` (one collection `items { title }`), `schema.compiled.json`, migrations `0001_items.sql`, `0002_tokens.sql`; `src/lib.rs` `DECL` (:52; `migrations` :59), `Fbtest::router` (:155). `crates/ferrobase/tests/rust_packages.rs` runs an app with `fbtest`.

## Facts to verify (Part B)

Each is answered by a test before the code that depends on it. The implementer writes the answer below the item.

- **B1 (Task 1).** The core schema compiles a rule `inList(user.role, [MANAGER_ROLES_MARKER])` to `{"_user":{"role":{"_in":["$managerRoles"]}}}` (the one form that `fill_manager_roles` accepts), and `ne(user.role, 'guest')` on a core collection, and `relation('users', …)` inside `core` resolves to the core `users` (the same object). Test **G1** in `crates/ferrobase/tests/core.rs`.
  - Answer: yes. `inList(user.role, [MANAGER_ROLES_MARKER])` compiles to `{"_user":{"role":{"_in":["$managerRoles"]}}}`. `ne(user.role, 'guest')` compiles to `{"_user":{"role":{"_neq":"guest"}}}` (`_neq`, not `_ne`). `relation('users', …)` inside `core` resolves to the core `users` (G1). Built names differ from the plan text: `user_groups` and `group_id`, because `group` and `groups` are SQLite keywords.
- **B2 (Task 2).** A `BEFORE` trigger with `RAISE(ABORT, …)` and no write passes the 1c guard with no entry in `AUTH_GUARD.triggers` (the guard checks writes of private tables only). Test **N1**. When the guard refuses, the implementer adds the trigger to `AUTH_GUARD.triggers` and writes it here.
  - Answer: yes. A `BEFORE` trigger with `RAISE(ABORT)` and no write passes the guard. The two triggers are in `PRIVATE_OBJECTS`, which feeds `AUTH_GUARD.triggers`, so the guard also protects them from a drop. No separate entry is needed (N1, N2).
- **B3 (Task 2).** `rusqlite` gives the text of `RAISE(ABORT, 'group_name_length')` as the message of the error, with the extended code `SQLITE_CONSTRAINT_TRIGGER`. Test **N1**.
  - Answer: yes. The error is a `SqliteFailure` with the extended code `SQLITE_CONSTRAINT_TRIGGER` and the message exactly `group_name_length` (N1).
- **B4 (Task 1).** The cascade of a `users` delete removes `group_members` rows in the same commit, and the commit's `changes` list each removed row (the capture of a cascade). Test **G4**.
  - Answer: yes. A `users` delete removes both `group_members` rows in the same commit, and each removed row is in the `changes` of the commit (`new: None`). A group delete does the same for its 3 rows. Other rows stay (G4).

---

### Task 1: The collections, the rules and the migration **[Security]**

**Files:** see the File Map.

**Interfaces:**
- Consumes: facts A1-A7, A11, A12; B1, B4.
- Produces:

```ts
// client/src/schema.ts — `core` gets, after `app_passwords` (rulings 2, 3, 6, 7):
groups: collection({
    fields: {
        name: text({ required: true, unique: true }),
        description: text(),
    },
    rules: {
        read: () => ne(user.role, 'guest'),
        create: () => inList(user.role, [MANAGER_ROLES_MARKER]),
        update: () => inList(user.role, [MANAGER_ROLES_MARKER]),
        delete: () => inList(user.role, [MANAGER_ROLES_MARKER]),
    },
}),
group_members: collection({
    fields: {
        group: relation('groups', { required: true, onDelete: 'cascade' }),
        user: relation('users', { required: true, onDelete: 'cascade' }),
    },
    indexes: [{ fields: ['group', 'user'], unique: true }, { fields: ['user'] }],
    rules: { /* as `groups` */ },
}),
// The type annotation of `core` gets the two entries.
```

```rust
// crates/ferrobase/src/core_package.rs: MIGRATIONS: [(&str, &str); 6] (dav-1a's 0005, then 0006_groups).
// crates/ferrobase-data/src/names.rs: RESERVED_PACKAGE_NAMES gets "group" and "groups" (sorted).
```

**Rules:**
- The exact builder calls (`ne`, `inList`, the form of a rule with no row argument) follow the existing rules of `client/src/schema.ts`; the implementer reads them first and writes the form it used in the commit body.
- The migration comes from the generator: the implementer changes `client/src/schema.ts`, runs the bless mode of `crates/ferrobase/tests/core.rs` (it writes `schema.compiled.json` and `0006_groups.sql`), adds the file to `MIGRATIONS`, and copies the two compiled collections into `CORE_SCHEMA`.

- [ ] **Step 1: Write the failing tests:**
  - In `crates/ferrobase/tests/core.rs`:
    - **G1 `the_core_schema_has_groups_and_members`** (B1): the compiled core schema has `groups` with `name` (required, unique) and `description`, and `group_members` with `group` (relation `groups`, cascade, required), `user` (relation `users`, cascade, required), the unique index (`group`, `user`) and the index `user`; the read rule of each is `role != guest`; each write rule in `schema.compiled.json` is `role in ["$managerRoles"]`, and after `fill_manager_roles` with `["owner", "admin"]` it is `role in ["owner", "admin"]`.
    - **G2 `only_managers_write_groups`:** with the model of `users_not_writable` (`person(name, role)`), the core schema filled with the manager roles `["lead"]` (a name that is not `owner` or `admin`): a `lead` inserts, updates and deletes a group and a membership; an `owner`, an `admin`, a `member` and a `guest` get `rule_denied` for each, and no row changed (a read with full authority). Twin: filled with `["owner", "admin"]`, the `owner` and the `admin` pass and the `lead` is `rule_denied`. With the default (an empty setting, `[]`), each role is `rule_denied`.
    - **G3 `guests_do_not_read_groups`:** `visible_fields` of a `guest` for `groups` and `group_members` is empty; of a `member` it has each row (twin).
    - **G4 `a_deleted_user_or_group_leaves_no_member_row`** (B4): a user in two groups is deleted: both membership rows go in the same commit, and the commit lists both; a group with three members is deleted: the three rows go; the other group's rows stay (twin).
    - **G5 `a_name_and_a_pair_are_unique`:** a second group `team` is `unique` (the code of a unique refusal); `Team` passes (ruling 6); a second (`group`, `user`) pair is refused.
  - In `crates/ferrobase/tests/reserved_names.rs`: **R5 `group_names_are_reserved`:** `group` and `groups` are reserved package names; a package named `group` is refused by the name check.
- [ ] **Step 2: Add the collections with rules that give a wrong answer** (each rule `true`), run the bless mode once, and run `cargo test -p ferrobase --features test-support --test core --test reserved_names` — Expected: FAIL on G1, G2, G3, R5.
- [ ] **Step 3: Implement** by the rulings. Mutation-check G2 (each write rule set to the read rule; each write rule set to the literal `['owner', 'admin']`), G3 (the read rule `true`), G4 (`onDelete: 'restrict'` on `user`), R5.
- [ ] **Step 4: Run** `cargo test -p ferrobase --features test-support --test core --test reserved_names --test routes_auth --test route_keys`, `cargo test -p ferrobase-sync --features test-support --test envelope`, `cargo test -p ferrobase-auth --features test-support --test schema --test guard`, `cargo test -p ferrobase-js --features test-support --test packages_table --test packages_primitives`, `cargo test -p ferrobase-data --features test-support --lib names`, `pnpm --dir client exec tsc --noEmit` and the vitest files of `client/tests` that read the core schema (the implementer names them) — Expected: PASS. Known-breakable: each test that compares or prints the whole core schema (`core.rs`, `envelope.rs`, `routes_auth.rs`, `route_keys.rs`, `packages_table.rs`, `packages_primitives.rs`, `ferrobase-auth/tests/{schema.rs,guard.rs}`), the sort test of `RESERVED_PACKAGE_NAMES`. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add client/src/schema.ts crates/ferrobase/core crates/ferrobase/src/core_package.rs crates/ferrobase-sync/src/test_support.rs crates/ferrobase-data/src/names.rs crates/ferrobase/tests
git commit -m "core: the collections groups and group_members"
```

### Task 2: The length of a group name **[Security]**

**Files:** see the File Map.

**Interfaces:**
- Consumes: Task 1; facts A8, A9, A10; B2, B3.
- Produces:

```rust
// crates/ferrobase-auth/src/schema.rs — TRIGGERS and PRIVATE_OBJECTS get (ruling 4):
//   CREATE TRIGGER "groups_name_check_insert" BEFORE INSERT ON "groups"
//   BEGIN SELECT RAISE(ABORT, 'group_name_length') WHERE length(NEW."name") NOT BETWEEN 1 AND 100; END
//   CREATE TRIGGER "groups_name_check_update" BEFORE UPDATE OF "name" ON "groups"
//   BEGIN SELECT RAISE(ABORT, 'group_name_length') WHERE length(NEW."name") NOT BETWEEN 1 AND 100; END
// crates/ferrobase-data/src/database.rs (ruling 5):
/// The messages of trigger checks that are a refusal of the row, not a fault of the store.
pub(crate) const CHECK_TRIGGER_MESSAGES: &[&str] = &["group_name_length"];
// sqlite_error: SQLITE_CONSTRAINT_TRIGGER with a message in CHECK_TRIGGER_MESSAGES => WriteError::InvalidRow.
```

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase-auth/tests/groups.rs` (with `TestAuth`, roles set through `SettingsPatch::set("auth.roles", …)` so that `owner`, `admin`, `member` and `guest` exist, and `auth.managerRoles` set to `owner,admin`, so that an admin is a manager):
  - **N1 `a_name_must_have_1_to_100_characters`** (B2, B3): an admin's sync insert of a group with the name `""` and with 101 characters is `invalid_row` and no row exists; 1 and 100 characters pass (twin); 100 characters of a 2-byte letter pass (the count is of characters).
  - **N2 `an_update_is_checked_too`:** an update of `name` to `""` is `invalid_row` and the row keeps its name; an update of `description` only passes; a write with full authority (`system_write`) of a 101-character name is `InvalidRow` too.
  - **N3 `the_trigger_comes_back`:** `install` after a drop of `groups_name_check_insert` makes it again (the model of the existing trigger tests).
- [ ] **Step 2: Run** `cargo test -p ferrobase-auth --features test-support --test groups` — Expected: FAIL on N1 and N2 (no trigger).
- [ ] **Step 3: Implement.** Mutation-check N1 (remove the insert trigger; then remove the message from `CHECK_TRIGGER_MESSAGES`: the code becomes `storage`), N2 (remove the update trigger).
- [ ] **Step 4: Run** `cargo test -p ferrobase-auth --features test-support --test groups --test schema --test guard`, `cargo test -p ferrobase-data --features test-support --lib`, `cargo test -p ferrobase --features test-support --test core` — Expected: PASS. Known-breakable: a test that counts `TRIGGERS` or `PRIVATE_OBJECTS`. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase-auth crates/ferrobase-data/src/database.rs
git commit -m "core: a group name has 1 to 100 characters"
```

### Task 3: The commit watch

**Files:** see the File Map.

**Interfaces:**
- Consumes: Task 1; fact A13.
- Produces:

```rust
// crates/ferrobase-data/src/database.rs (rulings 9, 10)
impl Database {
    /// A receiver of the `_meta.seq` of the newest commit that published changes. A rolled-back write does not change
    /// it. The value moves after the commit is durable and after `on_commit` returned.
    #[must_use]
    pub fn commit_wake(&self) -> tokio::sync::watch::Receiver<u64>;
}
```

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase-data/tests/commit_wake.rs` (a `Database` with the core schema of the tests and the two group collections):
  - **W1 `a_group_write_moves_the_wake`:** a receiver from `commit_wake`; an insert of a group with full authority; `changed()` resolves (under `HANG_GUARD`) and the value equals `Database::seq()`; the commit that `on_commit` got lists the row of `groups`; an insert of a `group_members` row moves it again.
  - **W2 `a_rollback_does_not_move_it`:** a write that fails (a second group with the same name) leaves `has_changed()` false and the value the same; a later write moves it (twin).
  - **W3 `the_wake_follows_on_commit`:** an `on_commit` callback that records the value of a `commit_wake` receiver sees the old value (the wake sends after it).
- [ ] **Step 2: Add `commit_wake` with a sender that never sends**; run `cargo test -p ferrobase-data --features test-support --test commit_wake` — Expected: FAIL on W1.
- [ ] **Step 3: Implement** (the model of `wake`: a field, a clone into the writer side, `send_replace(seq)` after `on_commit` in `publish`). Mutation-check W1 (no send), W3 (send before `on_commit`).
- [ ] **Step 4: Run** `cargo test -p ferrobase-data --features test-support --test commit_wake --test jobs` and `--lib` — Expected: PASS. Known-breakable: a test that builds `WriterSide` or calls `writer_loop`. Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase-data
git commit -m "data: a watch of the newest commit"
```

### Task 4: A package rule on `group_members` **[Security]**

**Files:** see the File Map.

**Interfaces:**
- Consumes: Tasks 1, 3; facts A1, A5, A14.
- Produces: the fbtest collection `shared` (ruling 11) and its migration `0003_shared.sql`.

- [ ] **Step 1: Write the failing tests** in `crates/ferrobase/tests/rust_groups.rs` (an app with `fbtest`, a server on port 0, `auth.managerRoles` set to `owner,admin`, users made through the auth test support, rows of `fbtest/shared` written with full authority by the test's seed path):
  - **F1 `a_member_reads_the_rows_of_its_group`:** groups A and B; a row of `shared` in A; alice in A reads it; bob in B only does not (empty snapshot); carol in no group does not.
  - **F2 `a_removed_member_loses_the_row`:** alice subscribed to `shared`; the admin deletes alice's membership through sync; alice's socket gets the delete of the row (the rule's dependency on `group_members`); a new membership brings it back (twin).
  - **F3 `a_deleted_group_takes_its_rows`:** a delete of A removes its `shared` rows (cascade) and its members.
- [ ] **Step 2: Add `shared` with the read rule `true`**, bless the fbtest schema; run `cargo test -p ferrobase --features test-support,pkg-fbtest --test rust_groups` — Expected: FAIL on F1.
- [ ] **Step 3: Implement** the rule of ruling 11. Mutation-check F1 (drop the `eq(m.user, user.id)` part), F2.
- [ ] **Step 4: Run** `cargo test -p ferrobase --features test-support,pkg-fbtest --test rust_groups --test rust_packages`, `cargo test -p ferrobase-pkg-fbtest --test schema --test runtime` — Expected: PASS. Known-breakable: the fbtest schema test, a test that counts fbtest collections or migrations. When F2 fails because a rule's dependency on another collection does not trigger a re-evaluation, the implementer stops and reports (the spec's membership rule of mail depends on it). Then the last commands.
- [ ] **Step 5: Commit**

```bash
git add crates/ferrobase-pkg-fbtest crates/ferrobase/tests/rust_groups.rs
git commit -m "fbtest: a collection whose rule reads group_members"
```

### Task 5: Docs, the spec and the full suites

- [ ] **Step 1:** `README.md`: the core collections `groups` and `group_members` (fields, rules, the length rule and its code `invalid_row`, the reserved names, an example rule with `exists(core.group_members, …)`). `client/README.md`: the two collections. The answers of B1-B4 in this plan.
- [ ] **Step 2:** Spec section 34: "core-groups: built in `<commit>`" with the decisions of rulings 2, 4, 5, 6, 9 and 11.
- [ ] **Step 3:** The controller runs on the Linux machine: `CARGO_HOME=$HOME/code/vendor/cargo cargo test --workspace --all-features` and `pnpm --dir client test` — Expected: PASS. Then the last commands.
- [ ] **Step 4: Commit**

```bash
git add README.md client/README.md docs
git commit -m "docs: core groups"
```

## Self-review

- Spec 8.6, each row: `groups` fields, unique name, read and write rules (Task 1, rulings 2, 3); the name length (Task 2); `group_members` fields, cascades and both indexes (Task 1); core migration after `0005` made by the generator (Task 1, ruling 1); a package names them in relations and rules (Task 4); `follow()` sees group changes (Task 3 here, the handle in mail-1b, ruling 9); a deleted user leaves each group (G4); the three named tests (G2, G4, F1-F2).
- Spec 29: "the core migration, `follow()` of these two collections": the migration is Task 1; the wake and the capture of group writes are Task 3; the stream is mail-1b (ruling 9).
- No placeholder. Each new name in a task's "Produces" is used by a later task or a named later part. The rulings name each place where the spec is silent: the manager roles and their empty default, the trigger, the error mapping, the case of names, the reserved names, the split of `follow()`.
