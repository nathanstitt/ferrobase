# Thin Slice (Sub-project 0.5) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** One `ferrobase` binary serves an example One app end to end on macOS and Linux: a live list from a query subscription, a write that reaches a second browser, a TypeScript hook that changes or rejects a write, and an access rule that hides a row.

**Architecture:** A Cargo workspace with four library crates and one binary. `ferrobase-data` owns SQLite, the expression tree, record writes and the change feed. `ferrobase-js` runs hooks in QuickJS. `ferrobase-sync` owns the WebSocket protocol and subscription matching. `ferrobase-build` builds the web SPA and the server-code bundle with Rolldown. The binary connects them. A TypeScript client package gives a TanStack DB collection.

**Tech Stack:** Rust 1.100.1, rusqlite (bundled SQLite, preupdate hook), tokio, axum, rquickjs, rolldown 1.3.2, serde, proptest; TypeScript, TanStack DB, One (onestack.dev), Playwright, vitest; GitHub Actions.

**Spec:** `docs/specs/2026-11-30-thin-slice-design.md`. Parent: `docs/specs/2026-11-30-ferrobase-design.md`. Spike evidence: `spike/answers/`.

## Global Constraints

- Work on the branch `thin-slice`, from `main`.
- Rust toolchain: `1.100.1`, pinned in `rust-toolchain.toml` at the repository root. Rolldown needs rustc 1.97 or later.
- `ferrobase build` and `ferrobase serve` must not start Node, Bun or Deno, and must not need them on `PATH`. Code outside tests must not use `std::process::Command`; this slice has no helper executable. Tests start the `ferrobase` binary with it.
- Node is permitted only to install `node_modules` (pnpm or npm, never Bun) and to run test tools (Playwright, vitest).
- Pin `rolldown = "=1.3.2"`. Pin `rquickjs = "=0.15.0"`.
- **Do not write Rolldown, rquickjs, rusqlite preupdate-hook, axum WebSocket or TanStack DB calls from memory.** For Rolldown and rquickjs, the working calls are in `spike/crates/spike-build/src/web.rs`, `uniwind_probe.rs` and `tailwind_probe.rs`. For the others, read docs.rs or the package's docs at the pinned version before you write the call. A code block in this plan that uses one of these APIs shows the intended structure; correct the call to the real API and record the difference in the commit message.
- No value goes into SQL text. Identifiers (collection and field names) come from the schema and are checked against `^[a-z][a-z0-9_]*$` when the schema is loaded.
- Error text for a user or an agent: a stable `code` and a message that names the failing input.
- TypeScript style: 4-space indent, single quotes, no semicolons. No `any`.
- Each task ends with `cargo test --workspace` green (and the task's other checks), and a commit.
- A failing check is diagnosed and fixed at its cause. Do not re-run to get a pass, raise a timeout, or skip a check.

## Review Focus

Inputs and failure modes that the spec implies and that are most likely to hurt a user. Each has a test in the task named.

1. **A batch whose second operation fails.** Expected: no row of the batch is stored, no change event is sent, and the sequence number does not move. Test in Task 4.
2. **A hook that never returns.** Expected: the write fails with `hook_timeout` after about 100 ms, and the next write works. Tests in Task 5 and Task 7.
3. **A row that an update makes visible or hidden.** Expected: the other user's subscription gets `insert` or `delete`, not `update`. Tests in Task 6 and Task 11.
4. **A malformed or hostile message:** unknown collection, a `where` with a `user` node, an unknown field, text that is not JSON, a title with a quote and SQL text in it. Expected: an `error` or `writeResult` with a code, the connection stays open, and the title is stored as written. Tests in Task 4 and Task 7.
5. **The server stops while a client is connected.** Expected: the client reconnects, subscribes again, and the list is correct with no reload. Test in Task 10.

---

## File Structure

```
Cargo.toml                         # workspace: members crates/*; shared dependency versions
rust-toolchain.toml
.gitignore
crates/ferrobase-data/src/
    lib.rs                         # re-exports
    scalar.rs                      # Scalar, Row
    expr.rs                        # Expr: JSON form, check, to_sql, eval
    schema.rs                      # Schema, Collection, FieldType, Rules; load and validate
    database.rs                    # Database: open, migrate, query, write; writer thread
    capture.rs                     # preupdate hook → Change
crates/ferrobase-data/tests/
    expr_differential.rs           # proptest: eval against SQLite
    database.rs                    # writes, rules, batches, change feed
crates/ferrobase-js/src/lib.rs     # HookRuntime: load a bundle, call a hook, time limit
crates/ferrobase-js/tests/hooks.rs
crates/ferrobase-sync/src/
    lib.rs
    protocol.rs                    # ClientMessage, ServerMessage
    matching.rs                    # event_for(subscription, change)
    server.rs                      # axum router, connection task, commit fan-out
crates/ferrobase-sync/tests/protocol.rs
crates/ferrobase-build/src/
    lib.rs
    web.rs                         # web SPA build (from the spike)
    server_bundle.rs               # server-code bundle
crates/ferrobase-build/tests/build.rs
crates/ferrobase/src/
    main.rs                        # CLI: build, serve
    app.rs                         # load an app directory: schema, migrations, bundles
    http.rs                        # static files with SPA fallback, mounts /ws
client/
    package.json, tsconfig.json, vitest.config.ts
    src/index.ts                   # exports
    src/connection.ts              # connect(): hello, reconnect, resubscribe, write, settle
    src/collection.ts              # ferrobaseCollection(): TanStack DB collection options
    src/protocol.ts                # message types (mirror of protocol.rs)
    tests/collection.test.ts       # against a real ferrobase process
    tests/server.ts                # starts and stops the binary for tests
example/
    package.json, pnpm-workspace.yaml, vite.config.ts, tsconfig.json
    app/_layout.tsx, app/index.tsx
    lib/db.ts                      # connection and collection
    packages/notes/schema.json
    packages/notes/migrations/0001_notes.sql
    packages/notes/server.ts
e2e/
    package.json, playwright.config.ts
    start-server.sh                # release binary, clean PATH, temporary data directory
    notes.spec.ts
.github/workflows/ci.yml
README.md
```

---

### Task 1: Workspace and a Linux build in CI

The spike has no Linux evidence. This task proves that the heavy native dependencies build on all three targets before any feature exists.

**Files:**
- Create: `Cargo.toml`, `rust-toolchain.toml`, `.gitignore`, `crates/ferrobase/Cargo.toml`, `crates/ferrobase/src/main.rs`, `.github/workflows/ci.yml`

**Interfaces:**
- Produces: a workspace where `cargo test --workspace` and `cargo build --release -p ferrobase` work; the binary prints its version.

- [ ] **Step 1: Create the branch and the workspace files**

```bash
cd /Users/nas/code/ferrobase && git checkout -b thin-slice
```

`rust-toolchain.toml`:
```toml
[toolchain]
channel = "1.100.1"
```

`Cargo.toml`:
```toml
[workspace]
resolver = "2"
members = ["crates/*"]
exclude = ["spike"]

[workspace.package]
version = "0.0.1"
edition = "2021"
license = "MIT"

[workspace.dependencies]
anyhow = "1"
thiserror = "2"
serde = { version = "1", features = ["derive"] }
serde_json = "1"
tokio = { version = "1", features = ["full"] }
rusqlite = { version = "0.37", features = ["bundled", "preupdate_hook"] }
rquickjs = "=0.15.0"
rolldown = "=1.3.2"
axum = { version = "0.8", features = ["ws"] }
proptest = "1"
tempfile = "3"

[profile.release]
debug = false
```

If `cargo` reports that a version above does not exist, use the newest published version and record it in the commit message.

`.gitignore`:
```
target/
node_modules/
dist/
*.tsbuildinfo
test-results/
playwright-report/
```

- [ ] **Step 2: Write a binary that links every heavy dependency, with a failing test**

`crates/ferrobase/Cargo.toml`:
```toml
[package]
name = "ferrobase"
version.workspace = true
edition.workspace = true
license.workspace = true

[dependencies]
anyhow.workspace = true
tokio.workspace = true
rusqlite.workspace = true
rquickjs.workspace = true
rolldown.workspace = true
axum.workspace = true
```

`crates/ferrobase/src/main.rs`:
```rust
fn main() {
    println!("ferrobase {}", env!("CARGO_PKG_VERSION"));
}

#[cfg(test)]
mod tests {
    /// The native parts (SQLite with the preupdate hook, QuickJS, Rolldown) must build and run on each target.
    #[test]
    fn native_dependencies_work() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        let options: Vec<String> = db
            .prepare("PRAGMA compile_options")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert!(options.iter().any(|o| o == "ENABLE_PREUPDATE_HOOK"), "SQLite has no preupdate hook: {options:?}");

        let runtime = rquickjs::Runtime::new().unwrap();
        let context = rquickjs::Context::full(&runtime).unwrap();
        let sum: i32 = context.with(|ctx| ctx.eval("1 + 2").unwrap());
        assert_eq!(sum, 3);

        // Rolldown: the type must link; a build runs in Task 8.
        let _ = rolldown::BundlerOptions::default();
    }
}
```

- [ ] **Step 3: Run the test**

Run: `cargo test -p ferrobase`
Expected: PASS, 1 test. If `ENABLE_PREUPDATE_HOOK` is absent, the rusqlite feature name is wrong for the pinned version; correct it from docs.rs.

- [ ] **Step 4: Write the CI workflow**

`.github/workflows/ci.yml`:
```yaml
name: ci
on:
    push:
    pull_request:
jobs:
    rust:
        strategy:
            fail-fast: false
            matrix:
                os: [ubuntu-24.04, ubuntu-24.04-arm, macos-15]
        runs-on: ${{ matrix.os }}
        steps:
            - uses: actions/checkout@v4
            - name: Install the pinned Rust toolchain
              run: rustup show
            - uses: Swatinem/rust-cache@v2
            - run: cargo test --workspace
            - run: cargo build --release -p ferrobase
            - run: ./target/release/ferrobase
```

- [ ] **Step 5: Prove the Linux build locally if no remote exists**

The repository may have no GitHub remote yet (`git remote -v`). If it has one, push the branch and read the three job results. If it has none, ask the human for one of: a remote, or a Linux machine. Do not use Docker without the human's approval. Record in the commit message which of the three targets were really run.

- [ ] **Step 6: Commit**

```bash
git add Cargo.toml Cargo.lock rust-toolchain.toml .gitignore crates .github
git commit -m "feat: workspace with the native dependencies, and CI on three targets"
```

---

### Task 2: Expression tree

**Files:**
- Create: `crates/ferrobase-data/Cargo.toml`, `src/lib.rs`, `src/scalar.rs`, `src/expr.rs`, `tests/expr_differential.rs`

**Interfaces:**
- Produces:
  - `pub enum Scalar { Null, Bool(bool), Int(i64), Real(f64), Text(String) }`
  - `pub type Row = std::collections::BTreeMap<String, Scalar>`
  - `pub struct User { pub id: String }`
  - `pub enum Expr { Field(String), User(String), Value(Scalar), Eq(Box<Expr>, Box<Expr>), Ne(..), Lt(..), Lte(..), Gt(..), Gte(..), And(Vec<Expr>), Or(Vec<Expr>), Not(Box<Expr>) }`
  - `impl Expr { pub fn check(&self, fields: &BTreeSet<String>, allow_user: bool) -> Result<(), ExprError>; pub fn eval(&self, row: &Row, user: &User) -> bool; pub fn to_sql(&self, user: &User) -> (String, Vec<Scalar>) }`
  - `pub enum ExprError { UnknownField(String), UserNotAllowed, UnknownUserValue(String) }`

- [ ] **Step 1: Crate manifest**

`crates/ferrobase-data/Cargo.toml`:
```toml
[package]
name = "ferrobase-data"
version.workspace = true
edition.workspace = true
license.workspace = true

[dependencies]
anyhow.workspace = true
thiserror.workspace = true
serde.workspace = true
serde_json.workspace = true
rusqlite.workspace = true

[dev-dependencies]
proptest.workspace = true
tempfile.workspace = true
```

- [ ] **Step 2: Write the failing unit tests**

At the end of `src/expr.rs` (create the file with only this module first):
```rust
#[cfg(test)]
mod tests {
    use super::*;
    use crate::scalar::{Row, Scalar};

    fn row(pairs: &[(&str, Scalar)]) -> Row {
        pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
    }

    fn user() -> User {
        User { id: "alice".into() }
    }

    #[test]
    fn json_form_round_trips() {
        let json = r#"{"or":[{"eq":[{"field":"private"},{"value":false}]},{"eq":[{"field":"owner"},{"user":"id"}]}]}"#;
        let expr: Expr = serde_json::from_str(json).unwrap();
        assert_eq!(serde_json::to_string(&expr).unwrap(), json);
    }

    #[test]
    fn eq_and_ne_are_null_safe() {
        let both_null = Expr::Eq(Box::new(Expr::Field("a".into())), Box::new(Expr::Value(Scalar::Null)));
        assert!(both_null.eval(&row(&[("a", Scalar::Null)]), &user()));
        assert!(!both_null.eval(&row(&[("a", Scalar::Int(1))]), &user()));
        let ne = Expr::Ne(Box::new(Expr::Field("a".into())), Box::new(Expr::Value(Scalar::Null)));
        assert!(ne.eval(&row(&[("a", Scalar::Int(1))]), &user()));
    }

    #[test]
    fn ordering_with_null_is_false() {
        let lt = Expr::Lt(Box::new(Expr::Field("a".into())), Box::new(Expr::Value(Scalar::Int(5))));
        assert!(!lt.eval(&row(&[("a", Scalar::Null)]), &user()));
        assert!(lt.eval(&row(&[("a", Scalar::Int(4))]), &user()));
    }

    #[test]
    fn text_and_number_are_never_equal() {
        let eq = Expr::Eq(Box::new(Expr::Field("a".into())), Box::new(Expr::Value(Scalar::Int(1))));
        assert!(!eq.eval(&row(&[("a", Scalar::Text("1".into()))]), &user()));
    }

    #[test]
    fn int_and_real_compare_as_numbers_and_bool_is_zero_or_one() {
        let eq = Expr::Eq(Box::new(Expr::Value(Scalar::Int(1))), Box::new(Expr::Value(Scalar::Real(1.0))));
        assert!(eq.eval(&Row::new(), &user()));
        let flag = Expr::Eq(Box::new(Expr::Field("b".into())), Box::new(Expr::Value(Scalar::Bool(true))));
        assert!(flag.eval(&row(&[("b", Scalar::Int(1))]), &user()));
    }

    #[test]
    fn empty_and_is_true_and_empty_or_is_false() {
        assert!(Expr::And(vec![]).eval(&Row::new(), &user()));
        assert!(!Expr::Or(vec![]).eval(&Row::new(), &user()));
    }

    #[test]
    fn user_value_resolves() {
        let mine = Expr::Eq(Box::new(Expr::Field("owner".into())), Box::new(Expr::User("id".into())));
        assert!(mine.eval(&row(&[("owner", Scalar::Text("alice".into()))]), &user()));
        assert!(!mine.eval(&row(&[("owner", Scalar::Text("bob".into()))]), &user()));
    }

    #[test]
    fn check_rejects_an_unknown_field_and_a_user_node_in_a_filter() {
        let fields: std::collections::BTreeSet<String> = ["title".to_string()].into();
        assert_eq!(Expr::Field("nope".into()).check(&fields, true), Err(ExprError::UnknownField("nope".into())));
        assert_eq!(Expr::User("id".into()).check(&fields, false), Err(ExprError::UserNotAllowed));
        assert_eq!(Expr::User("email".into()).check(&fields, true), Err(ExprError::UnknownUserValue("email".into())));
    }

    #[test]
    fn to_sql_binds_every_value() {
        let expr = Expr::Eq(Box::new(Expr::Field("title".into())), Box::new(Expr::Value(Scalar::Text("x'; DROP TABLE notes;--".into()))));
        let (sql, params) = expr.to_sql(&user());
        assert!(!sql.contains("DROP"), "{sql}");
        assert!(params.contains(&Scalar::Text("x'; DROP TABLE notes;--".into())));
    }
}
```

Run: `cargo test -p ferrobase-data`
Expected: FAIL to compile (`Expr` is not defined).

- [ ] **Step 3: Write `scalar.rs`**

```rust
//! The values of a row.
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Scalar {
    Null,
    Bool(bool),
    Int(i64),
    Real(f64),
    Text(String),
}

pub type Row = BTreeMap<String, Scalar>;

/// The calling user. The slice has only an id.
#[derive(Debug, Clone, PartialEq)]
pub struct User {
    pub id: String,
}

impl rusqlite::ToSql for Scalar {
    fn to_sql(&self) -> rusqlite::Result<rusqlite::types::ToSqlOutput<'_>> {
        use rusqlite::types::{ToSqlOutput, Value, ValueRef};
        Ok(match self {
            Scalar::Null => ToSqlOutput::Owned(Value::Null),
            Scalar::Bool(value) => ToSqlOutput::Owned(Value::Integer(i64::from(*value))),
            Scalar::Int(value) => ToSqlOutput::Owned(Value::Integer(*value)),
            Scalar::Real(value) => ToSqlOutput::Owned(Value::Real(*value)),
            Scalar::Text(value) => ToSqlOutput::Borrowed(ValueRef::Text(value.as_bytes())),
        })
    }
}
```

- [ ] **Step 4: Write `expr.rs`**

```rust
//! One expression tree for access rules and subscription filters.
//! It compiles to SQL (for a query) and evaluates in memory (for a change event); both must agree.
use std::{cmp::Ordering, collections::BTreeSet};

use serde::{Deserialize, Serialize};

pub use crate::scalar::User;
use crate::scalar::{Row, Scalar};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Expr {
    Field(String),
    User(String),
    Value(Scalar),
    Eq(Box<Expr>, Box<Expr>),
    Ne(Box<Expr>, Box<Expr>),
    Lt(Box<Expr>, Box<Expr>),
    Lte(Box<Expr>, Box<Expr>),
    Gt(Box<Expr>, Box<Expr>),
    Gte(Box<Expr>, Box<Expr>),
    And(Vec<Expr>),
    Or(Vec<Expr>),
    Not(Box<Expr>),
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ExprError {
    #[error("unknown field \"{0}\"")]
    UnknownField(String),
    #[error("a filter cannot use a user value")]
    UserNotAllowed,
    #[error("unknown user value \"{0}\"; the only one is \"id\"")]
    UnknownUserValue(String),
}

/// A value's kind for comparison. Values of different kinds are never equal and never ordered.
#[derive(PartialEq)]
enum Kind {
    Null,
    Number,
    Text,
}

fn kind(value: &Scalar) -> Kind {
    match value {
        Scalar::Null => Kind::Null,
        Scalar::Bool(_) | Scalar::Int(_) | Scalar::Real(_) => Kind::Number,
        Scalar::Text(_) => Kind::Text,
    }
}

fn number(value: &Scalar) -> f64 {
    match value {
        Scalar::Bool(b) => f64::from(u8::from(*b)),
        Scalar::Int(i) => *i as f64,
        Scalar::Real(r) => *r,
        _ => 0.0,
    }
}

/// `None` when the two values are of different kinds or one is null.
fn compare(a: &Scalar, b: &Scalar) -> Option<Ordering> {
    match (kind(a), kind(b)) {
        (Kind::Number, Kind::Number) => number(a).partial_cmp(&number(b)),
        (Kind::Text, Kind::Text) => match (a, b) {
            (Scalar::Text(x), Scalar::Text(y)) => Some(x.as_bytes().cmp(y.as_bytes())),
            _ => None,
        },
        _ => None,
    }
}

fn equal(a: &Scalar, b: &Scalar) -> bool {
    match (kind(a), kind(b)) {
        (Kind::Null, Kind::Null) => true,
        _ => compare(a, b) == Some(Ordering::Equal),
    }
}

/// SQL for a value's kind: 'n' for a number, else SQLite's type name.
fn kind_sql(operand: &str) -> String {
    format!("(CASE typeof({operand}) WHEN 'integer' THEN 'n' WHEN 'real' THEN 'n' ELSE typeof({operand}) END)")
}

impl Expr {
    /// Checks the tree against a collection: each field exists; `user` only where it is permitted.
    pub fn check(&self, fields: &BTreeSet<String>, allow_user: bool) -> Result<(), ExprError> {
        match self {
            Expr::Field(name) if !fields.contains(name) => Err(ExprError::UnknownField(name.clone())),
            Expr::User(_) if !allow_user => Err(ExprError::UserNotAllowed),
            Expr::User(key) if key != "id" => Err(ExprError::UnknownUserValue(key.clone())),
            Expr::Field(_) | Expr::User(_) | Expr::Value(_) => Ok(()),
            Expr::Eq(a, b) | Expr::Ne(a, b) | Expr::Lt(a, b) | Expr::Lte(a, b) | Expr::Gt(a, b) | Expr::Gte(a, b) => {
                a.check(fields, allow_user)?;
                b.check(fields, allow_user)
            }
            Expr::And(items) | Expr::Or(items) => items.iter().try_for_each(|item| item.check(fields, allow_user)),
            Expr::Not(inner) => inner.check(fields, allow_user),
        }
    }

    fn operand(&self, row: &Row, user: &User) -> Scalar {
        match self {
            Expr::Field(name) => row.get(name).cloned().unwrap_or(Scalar::Null),
            Expr::User(_) => Scalar::Text(user.id.clone()),
            Expr::Value(value) => value.clone(),
            // a nested condition as an operand is its truth value
            other => Scalar::Bool(other.eval(row, user)),
        }
    }

    pub fn eval(&self, row: &Row, user: &User) -> bool {
        let ordered = |a: &Expr, b: &Expr, accept: fn(Ordering) -> bool| {
            compare(&a.operand(row, user), &b.operand(row, user)).is_some_and(accept)
        };
        match self {
            Expr::Eq(a, b) => equal(&a.operand(row, user), &b.operand(row, user)),
            Expr::Ne(a, b) => !equal(&a.operand(row, user), &b.operand(row, user)),
            Expr::Lt(a, b) => ordered(a, b, |o| o == Ordering::Less),
            Expr::Lte(a, b) => ordered(a, b, |o| o != Ordering::Greater),
            Expr::Gt(a, b) => ordered(a, b, |o| o == Ordering::Greater),
            Expr::Gte(a, b) => ordered(a, b, |o| o != Ordering::Less),
            Expr::And(items) => items.iter().all(|item| item.eval(row, user)),
            Expr::Or(items) => items.iter().any(|item| item.eval(row, user)),
            Expr::Not(inner) => !inner.eval(row, user),
            // a bare operand as a condition: true for a number that is not 0
            operand => matches!(kind(&operand.operand(row, user)), Kind::Number) && number(&operand.operand(row, user)) != 0.0,
        }
    }

    /// SQL text with `?` placeholders, and the values to bind, in order. Call `check` first:
    /// a field name goes into the text as a quoted identifier.
    pub fn to_sql(&self, user: &User) -> (String, Vec<Scalar>) {
        let mut params = Vec::new();
        let sql = self.condition_sql(user, &mut params);
        (sql, params)
    }

    /// Each call pushes the operand's bound value again, because the operand text can appear more than once.
    fn operand_sql(&self, user: &User, params: &mut Vec<Scalar>) -> String {
        match self {
            Expr::Field(name) => format!("\"{name}\""),
            Expr::User(_) => {
                params.push(Scalar::Text(user.id.clone()));
                "?".to_string()
            }
            Expr::Value(value) => {
                params.push(value.clone());
                "?".to_string()
            }
            other => other.condition_sql(user, params),
        }
    }

    fn condition_sql(&self, user: &User, params: &mut Vec<Scalar>) -> String {
        let same_kind = |a: &Expr, b: &Expr, params: &mut Vec<Scalar>| {
            let left = kind_sql(&a.operand_sql(user, params));
            let right = kind_sql(&b.operand_sql(user, params));
            format!("{left} = {right}")
        };
        let ordered = |a: &Expr, b: &Expr, op: &str, params: &mut Vec<Scalar>| {
            let kinds = same_kind(a, b, params);
            let not_null = kind_sql(&a.operand_sql(user, params));
            let left = a.operand_sql(user, params);
            let right = b.operand_sql(user, params);
            format!("({kinds} AND {not_null} <> 'null' AND {left} {op} {right})")
        };
        let equal = |a: &Expr, b: &Expr, params: &mut Vec<Scalar>| {
            let kinds = same_kind(a, b, params);
            let left = a.operand_sql(user, params);
            let right = b.operand_sql(user, params);
            format!("({kinds} AND {left} IS {right})")
        };
        match self {
            Expr::Eq(a, b) => equal(a, b, params),
            Expr::Ne(a, b) => format!("(NOT {})", equal(a, b, params)),
            Expr::Lt(a, b) => ordered(a, b, "<", params),
            Expr::Lte(a, b) => ordered(a, b, "<=", params),
            Expr::Gt(a, b) => ordered(a, b, ">", params),
            Expr::Gte(a, b) => ordered(a, b, ">=", params),
            Expr::And(items) if items.is_empty() => "(1)".to_string(),
            Expr::Or(items) if items.is_empty() => "(0)".to_string(),
            Expr::And(items) => format!("({})", items.iter().map(|i| i.condition_sql(user, params)).collect::<Vec<_>>().join(" AND ")),
            Expr::Or(items) => format!("({})", items.iter().map(|i| i.condition_sql(user, params)).collect::<Vec<_>>().join(" OR ")),
            Expr::Not(inner) => format!("(NOT {})", inner.condition_sql(user, params)),
            operand => {
                let kind = kind_sql(&operand.operand_sql(user, params));
                let value = operand.operand_sql(user, params);
                format!("({kind} = 'n' AND {value} <> 0)")
            }
        }
    }
}
```

`src/lib.rs`:
```rust
pub mod expr;
pub mod scalar;

pub use expr::{Expr, ExprError};
pub use scalar::{Row, Scalar, User};
```

Run: `cargo test -p ferrobase-data`
Expected: PASS, 9 tests.

- [ ] **Step 5: Write the differential test**

`tests/expr_differential.rs`:
```rust
//! `Expr::eval` and SQLite must give the same answer for every tree and every row.
use ferrobase_data::{Expr, Row, Scalar, User};
use proptest::prelude::*;

const FIELDS: &[&str] = &["t", "n", "r", "b"];

fn scalar() -> impl Strategy<Value = Scalar> {
    prop_oneof![
        Just(Scalar::Null),
        any::<bool>().prop_map(Scalar::Bool),
        (-5i64..5).prop_map(Scalar::Int),
        (-5i32..5).prop_map(|i| Scalar::Real(f64::from(i) / 2.0)),
        prop_oneof![Just(""), Just("1"), Just("a"), Just("alice"), Just("é"), Just("x'y")].prop_map(|s| Scalar::Text(s.to_string())),
    ]
}

fn operand() -> impl Strategy<Value = Expr> {
    prop_oneof![
        proptest::sample::select(FIELDS).prop_map(|f| Expr::Field(f.to_string())),
        Just(Expr::User("id".to_string())),
        scalar().prop_map(Expr::Value),
    ]
}

fn expr() -> impl Strategy<Value = Expr> {
    let comparison = (operand(), operand(), 0u8..6).prop_map(|(a, b, op)| {
        let (a, b) = (Box::new(a), Box::new(b));
        match op {
            0 => Expr::Eq(a, b),
            1 => Expr::Ne(a, b),
            2 => Expr::Lt(a, b),
            3 => Expr::Lte(a, b),
            4 => Expr::Gt(a, b),
            _ => Expr::Gte(a, b),
        }
    });
    comparison.prop_recursive(3, 16, 3, |inner| {
        prop_oneof![
            proptest::collection::vec(inner.clone(), 0..3).prop_map(Expr::And),
            proptest::collection::vec(inner.clone(), 0..3).prop_map(Expr::Or),
            inner.prop_map(|e| Expr::Not(Box::new(e))),
        ]
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]
    #[test]
    fn eval_agrees_with_sqlite(expr in expr(), t in scalar(), n in scalar(), r in scalar(), b in scalar()) {
        // each column holds a value of its own type, or null, as a real table does
        let t = if matches!(t, Scalar::Text(_)) { t } else { Scalar::Null };
        let n = if matches!(n, Scalar::Int(_)) { n } else { Scalar::Null };
        let r = if matches!(r, Scalar::Real(_)) { r } else { Scalar::Null };
        let b = if let Scalar::Bool(value) = b { Scalar::Int(i64::from(value)) } else { Scalar::Null };
        let row: Row = [("t", t.clone()), ("n", n.clone()), ("r", r.clone()), ("b", b.clone())]
            .into_iter().map(|(k, v)| (k.to_string(), v)).collect();
        let user = User { id: "alice".to_string() };

        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE x (t TEXT, n INTEGER, r REAL, b INTEGER)").unwrap();
        db.execute("INSERT INTO x VALUES (?, ?, ?, ?)", rusqlite::params![t, n, r, b]).unwrap();
        let (sql, params) = expr.to_sql(&user);
        let from_sqlite: Option<i64> = db
            .query_row(&format!("SELECT {sql} FROM x"), rusqlite::params_from_iter(params.iter()), |row| row.get(0))
            .unwrap();

        prop_assert_eq!(from_sqlite, Some(i64::from(expr.eval(&row, &user))), "sql: {}", sql);
    }
}
```

Run: `cargo test -p ferrobase-data --test expr_differential`
Expected: PASS. A failure prints the smallest tree that disagrees; correct `eval` or `to_sql` so that both follow the parity rules in the spec, section 5. Do not narrow the generator to make it pass.

- [ ] **Step 6: Commit**

```bash
git add crates/ferrobase-data Cargo.lock
git commit -m "feat(data): expression tree with SQL and in-memory evaluation, and a differential test"
```

---

### Task 3: Schema, database, migrations, queries

**Files:**
- Create: `crates/ferrobase-data/src/schema.rs`, `src/database.rs`, `tests/database.rs`
- Modify: `crates/ferrobase-data/src/lib.rs`

**Interfaces:**
- Consumes: `Expr`, `Row`, `Scalar`, `User`.
- Produces:
  - `pub enum FieldType { Text, Int, Real, Bool }`
  - `pub struct Rules { pub read: Option<Expr>, pub create: Option<Expr>, pub update: Option<Expr>, pub delete: Option<Expr> }`
  - `pub struct Collection { pub fields: BTreeMap<String, FieldType>, pub rules: Rules }`
  - `pub struct Schema { pub collections: BTreeMap<String, Collection> }`
  - `impl Schema { pub fn from_json(text: &str) -> Result<Schema, SchemaError>; pub fn merge(&mut self, other: Schema) -> Result<(), SchemaError> }`
  - `pub struct Database` with `pub fn open(dir: &Path, schema: Schema, options: Options) -> anyhow::Result<Database>`, `pub fn migrate(&self, package: &str, migrations_dir: &Path) -> anyhow::Result<Vec<String>>`, `pub fn query(&self, user: &User, collection: &str, filter: Option<&Expr>) -> Result<Snapshot, QueryError>`, `pub fn seq(&self) -> u64`
  - `pub struct Snapshot { pub rows: Vec<Row>, pub seq: u64 }`
  - `pub enum QueryError { UnknownCollection(String), InvalidExpression(ExprError), Storage(String) }`
  - `pub struct Options { pub hooks: HooksFactory, pub on_commit: Box<dyn Fn(Arc<Commit>) + Send> }` with `impl Default` (`NoHooks`, and an `on_commit` that does nothing)
  - The types that `Options` needs, declared in this task in `src/database.rs` and first used in Task 4: `pub struct Change { pub collection: String, pub old: Option<Row>, pub new: Option<Row> }`, `pub struct Commit { pub seq: u64, pub changes: Vec<Change> }`, `pub enum HookError { Rejected(String), Timeout }`, `pub trait Hooks { fn before_create(&mut self, collection: &str, row: Row) -> Result<Row, HookError>; fn before_update(&mut self, collection: &str, new: Row, old: &Row) -> Result<Row, HookError>; }`, `pub struct NoHooks;` (returns the row unchanged), `pub type HooksFactory = Box<dyn FnOnce() -> Box<dyn Hooks> + Send>`. The factory runs on the writer thread, because a QuickJS runtime cannot move between threads.

- [ ] **Step 1: Write the failing tests**

`tests/database.rs`:
```rust
use std::path::Path;

use ferrobase_data::{Database, Expr, Options, QueryError, Scalar, Schema, User};

const SCHEMA: &str = r#"{
    "collections": {
        "notes": {
            "fields": { "id": "text", "title": "text", "private": "bool", "owner": "text" },
            "rules": {
                "read": { "or": [{ "eq": [{ "field": "private" }, { "value": false }] }, { "eq": [{ "field": "owner" }, { "user": "id" }] }] },
                "create": { "eq": [{ "field": "owner" }, { "user": "id" }] },
                "update": { "eq": [{ "field": "owner" }, { "user": "id" }] },
                "delete": { "eq": [{ "field": "owner" }, { "user": "id" }] }
            }
        }
    }
}"#;

const MIGRATION: &str = "CREATE TABLE notes (id TEXT PRIMARY KEY, title TEXT NOT NULL, private INTEGER NOT NULL, owner TEXT NOT NULL, _version INTEGER NOT NULL DEFAULT 1);";

pub fn open(dir: &Path) -> Database {
    let migrations = dir.join("migrations");
    std::fs::create_dir_all(&migrations).unwrap();
    std::fs::write(migrations.join("0001_notes.sql"), MIGRATION).unwrap();
    let db = Database::open(&dir.join("data"), Schema::from_json(SCHEMA).unwrap(), Options::default()).unwrap();
    db.migrate("notes", &migrations).unwrap();
    db
}

fn alice() -> User {
    User { id: "alice".into() }
}

#[test]
fn a_migration_runs_one_time() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    assert_eq!(db.migrate("notes", &dir.path().join("migrations")).unwrap(), Vec::<String>::new());
}

#[test]
fn a_new_database_has_no_rows_and_sequence_zero() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let snapshot = db.query(&alice(), "notes", None).unwrap();
    assert!(snapshot.rows.is_empty());
    assert_eq!(snapshot.seq, 0);
}

#[test]
fn a_query_on_an_unknown_collection_fails_with_its_name() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    assert!(matches!(db.query(&alice(), "nope", None), Err(QueryError::UnknownCollection(name)) if name == "nope"));
}

#[test]
fn a_filter_cannot_use_a_user_value_or_an_unknown_field() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let with_user = Expr::Eq(Box::new(Expr::Field("owner".into())), Box::new(Expr::User("id".into())));
    assert!(matches!(db.query(&alice(), "notes", Some(&with_user)), Err(QueryError::InvalidExpression(_))));
    let unknown = Expr::Eq(Box::new(Expr::Field("nope".into())), Box::new(Expr::Value(Scalar::Int(1))));
    assert!(matches!(db.query(&alice(), "notes", Some(&unknown)), Err(QueryError::InvalidExpression(_))));
}

#[test]
fn a_schema_with_a_bad_name_or_a_rule_on_an_unknown_field_is_refused() {
    assert!(Schema::from_json(r#"{"collections":{"Notes; DROP":{"fields":{"id":"text"},"rules":{}}}}"#).is_err());
    assert!(Schema::from_json(r#"{"collections":{"notes":{"fields":{"id":"text"},"rules":{"read":{"eq":[{"field":"nope"},{"value":1}]}}}}}"#).is_err());
    assert!(Schema::from_json(r#"{"collections":{"notes":{"fields":{"title":"text"},"rules":{}}}}"#).is_err(), "a collection needs an id field");
}
```

Run: `cargo test -p ferrobase-data --test database`
Expected: FAIL to compile (`Database` is not defined).

- [ ] **Step 2: Write `schema.rs`**

- `FieldType` deserializes from `"text"`, `"int"`, `"real"`, `"bool"`.
- `Schema::from_json` parses, then validates: each collection and field name matches `^[a-z][a-z0-9_]*$` and does not start with `_`; each collection has `id` of type `text`; each rule passes `Expr::check(fields, true)`.
- `SchemaError` names the collection and the cause, for example: `collection "notes": rule "read": unknown field "nope"`.
- `Schema::merge` adds another package's collections and fails on a name that exists.
- `impl Collection { pub fn field_names(&self) -> BTreeSet<String> }`.

- [ ] **Step 3: Write `database.rs` (open, migrate, query)**

```rust
pub struct Database {
    dir: PathBuf,
    schema: Arc<Schema>,
    writer: std::sync::mpsc::Sender<WriterCommand>, // Task 4 adds the write command
    readers: Mutex<Vec<rusqlite::Connection>>,
}
```

- `open` creates `dir`, opens `dir/data.sqlite`, runs `PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON;`, and creates:
  ```sql
  CREATE TABLE IF NOT EXISTS _migrations (package TEXT NOT NULL, name TEXT NOT NULL, applied_at TEXT NOT NULL, PRIMARY KEY (package, name));
  CREATE TABLE IF NOT EXISTS _meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL);
  INSERT OR IGNORE INTO _meta (key, value) VALUES ('seq', 0);
  ```
  It starts the writer thread, which owns the one write connection, and opens 4 reader connections (`PRAGMA query_only = ON`).
- `migrate` runs on the writer thread: it lists `*.sql` in the directory in name order, skips each name that is in `_migrations` for the package, and runs each other file with `execute_batch` in one transaction with its ledger row. It returns the names that it applied. A failure names the file.
- `query`:
  1. Find the collection, or `UnknownCollection`.
  2. `filter.check(&fields, false)`, or `InvalidExpression`.
  3. Condition = the `read` rule AND the filter. No `read` rule gives no rows.
  4. On one reader connection, in one read transaction (`BEGIN DEFERRED`), read `SELECT value FROM _meta WHERE key = 'seq'`, then `SELECT <fields>, _version FROM "<collection>" WHERE <sql>` with the bound values. The read transaction makes the rows and the sequence number agree.
  5. Convert each column by its field type: a `bool` field gives `Scalar::Bool`.
- `seq()` reads `_meta` on a reader.

Add to `lib.rs`: `pub mod schema; pub mod database;` and the re-exports of the names in "Produces".

Run: `cargo test -p ferrobase-data`
Expected: PASS (the 5 new tests and all earlier ones).

- [ ] **Step 4: Commit**

```bash
git add crates/ferrobase-data
git commit -m "feat(data): schema, database, migrations with a ledger, and rule-filtered queries"
```

---

### Task 4: Writes, rules, hooks, and the change feed

**Files:**
- Create: `crates/ferrobase-data/src/capture.rs`
- Modify: `crates/ferrobase-data/src/database.rs`, `src/lib.rs`, `tests/database.rs`

**Interfaces:**
- Consumes: Task 3 (the database, and the declared types `Change`, `Commit`, `Hooks`, `HookError`, `NoHooks`, `HooksFactory`).
- Produces:
  - `pub enum Op { Insert { collection: String, row: Row }, Update { collection: String, id: String, set: Row }, Delete { collection: String, id: String } }`
  - Uses the types that Task 3 declared: `Change`, `Commit`, `Hooks`, `HookError`, `NoHooks`, `HooksFactory`.
  - `impl Database { pub fn write(&self, user: &User, ops: Vec<Op>) -> Result<u64, WriteError> }` — blocks until the writer thread answers; returns the commit's sequence number.
  - `pub enum WriteError { UnknownCollection(String), RuleDenied { collection: String, op: &'static str }, InvalidRow { collection: String, message: String }, HookRejected(String), HookTimeout, NotFound { collection: String, id: String }, Conflict { collection: String, id: String }, Storage(String) }` with `pub fn code(&self) -> &'static str` giving `unknown_collection`, `rule_denied`, `invalid_row`, `hook_rejected`, `hook_timeout`, `not_found`, `conflict`, `storage`.

- [ ] **Step 1: Write the failing tests**

Add to `tests/database.rs`:
```rust
use std::sync::{Arc, Mutex};

use ferrobase_data::{Commit, HookError, Hooks, Op, Row, WriteError};

fn note(id: &str, title: &str, private: bool, owner: &str) -> Row {
    [
        ("id", Scalar::Text(id.into())),
        ("title", Scalar::Text(title.into())),
        ("private", Scalar::Bool(private)),
        ("owner", Scalar::Text(owner.into())),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect()
}

fn insert(id: &str, title: &str, private: bool, owner: &str) -> Op {
    Op::Insert { collection: "notes".into(), row: note(id, title, private, owner) }
}

fn bob() -> User {
    User { id: "bob".into() }
}

/// Opens a database that records each commit.
fn open_recording(dir: &Path, hooks: ferrobase_data::HooksFactory) -> (Database, Arc<Mutex<Vec<Arc<Commit>>>>) {
    let migrations = dir.join("migrations");
    std::fs::create_dir_all(&migrations).unwrap();
    std::fs::write(migrations.join("0001_notes.sql"), MIGRATION).unwrap();
    let commits = Arc::new(Mutex::new(Vec::new()));
    let sink = commits.clone();
    let options = Options { hooks, on_commit: Box::new(move |commit| sink.lock().unwrap().push(commit)) };
    let db = Database::open(&dir.join("data"), Schema::from_json(SCHEMA).unwrap(), options).unwrap();
    db.migrate("notes", &migrations).unwrap();
    (db, commits)
}

#[test]
fn an_insert_is_stored_and_gets_sequence_one_and_one_change() {
    let dir = tempfile::tempdir().unwrap();
    let (db, commits) = open_recording(dir.path(), Box::new(|| Box::new(ferrobase_data::NoHooks)));
    assert_eq!(db.write(&alice(), vec![insert("n1", "First", false, "alice")]).unwrap(), 1);
    let snapshot = db.query(&alice(), "notes", None).unwrap();
    assert_eq!(snapshot.seq, 1);
    assert_eq!(snapshot.rows.len(), 1);
    assert_eq!(snapshot.rows[0]["title"], Scalar::Text("First".into()));
    assert_eq!(snapshot.rows[0]["private"], Scalar::Bool(false));
    assert_eq!(snapshot.rows[0]["_version"], Scalar::Int(1));
    let commits = commits.lock().unwrap();
    assert_eq!(commits.len(), 1);
    assert_eq!(commits[0].seq, 1);
    assert!(commits[0].changes[0].old.is_none());
    assert_eq!(commits[0].changes[0].new.as_ref().unwrap()["id"], Scalar::Text("n1".into()));
}

#[test]
fn the_create_rule_denies_a_row_for_another_owner() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let error = db.write(&alice(), vec![insert("n1", "Not mine", false, "bob")]).unwrap_err();
    assert_eq!(error.code(), "rule_denied");
}

#[test]
fn the_read_rule_hides_a_private_note_from_another_user() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    db.write(&alice(), vec![insert("n1", "Public", false, "alice"), insert("n2", "Secret", true, "alice")]).unwrap();
    assert_eq!(db.query(&alice(), "notes", None).unwrap().rows.len(), 2);
    let for_bob = db.query(&bob(), "notes", None).unwrap().rows;
    assert_eq!(for_bob.len(), 1);
    assert_eq!(for_bob[0]["id"], Scalar::Text("n1".into()));
}

#[test]
fn an_update_changes_the_row_raises_the_version_and_reports_old_and_new() {
    let dir = tempfile::tempdir().unwrap();
    let (db, commits) = open_recording(dir.path(), Box::new(|| Box::new(ferrobase_data::NoHooks)));
    db.write(&alice(), vec![insert("n1", "First", false, "alice")]).unwrap();
    let set: Row = [("private".to_string(), Scalar::Bool(true))].into();
    assert_eq!(db.write(&alice(), vec![Op::Update { collection: "notes".into(), id: "n1".into(), set }]).unwrap(), 2);
    let change = &commits.lock().unwrap()[1].changes[0];
    assert_eq!(change.old.as_ref().unwrap()["private"], Scalar::Bool(false));
    assert_eq!(change.new.as_ref().unwrap()["private"], Scalar::Bool(true));
    assert_eq!(change.new.as_ref().unwrap()["_version"], Scalar::Int(2));
}

#[test]
fn another_user_cannot_update_or_delete_and_a_missing_row_is_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    db.write(&alice(), vec![insert("n1", "First", false, "alice")]).unwrap();
    let delete = Op::Delete { collection: "notes".into(), id: "n1".into() };
    assert_eq!(db.write(&bob(), vec![delete]).unwrap_err().code(), "rule_denied");
    let missing = Op::Delete { collection: "notes".into(), id: "nope".into() };
    assert_eq!(db.write(&alice(), vec![missing]).unwrap_err().code(), "not_found");
}

/// Review Focus 1.
#[test]
fn a_batch_with_a_failing_second_operation_stores_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (db, commits) = open_recording(dir.path(), Box::new(|| Box::new(ferrobase_data::NoHooks)));
    let error = db.write(&alice(), vec![insert("n1", "Good", false, "alice"), insert("n2", "Bad", false, "bob")]).unwrap_err();
    assert_eq!(error.code(), "rule_denied");
    let snapshot = db.query(&alice(), "notes", None).unwrap();
    assert!(snapshot.rows.is_empty());
    assert_eq!(snapshot.seq, 0);
    assert!(commits.lock().unwrap().is_empty());
    assert_eq!(db.write(&alice(), vec![insert("n1", "Good", false, "alice")]).unwrap(), 1, "the sequence number did not move");
}

#[test]
fn a_duplicate_id_is_a_conflict_and_a_wrong_type_or_unknown_field_is_an_invalid_row() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    db.write(&alice(), vec![insert("n1", "First", false, "alice")]).unwrap();
    assert_eq!(db.write(&alice(), vec![insert("n1", "Again", false, "alice")]).unwrap_err().code(), "conflict");
    let mut wrong_type = note("n2", "x", false, "alice");
    wrong_type.insert("title".into(), Scalar::Int(5));
    let error = db.write(&alice(), vec![Op::Insert { collection: "notes".into(), row: wrong_type }]).unwrap_err();
    assert_eq!(error.code(), "invalid_row");
    assert!(error.to_string().contains("title"), "{error}");
    let mut unknown = note("n3", "x", false, "alice");
    unknown.insert("nope".into(), Scalar::Int(5));
    assert_eq!(db.write(&alice(), vec![Op::Insert { collection: "notes".into(), row: unknown }]).unwrap_err().code(), "invalid_row");
}

/// Review Focus 4.
#[test]
fn a_title_with_quotes_sql_text_and_emoji_is_stored_as_written() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let title = "Robert'); DROP TABLE notes;-- \"quoted\" 🚀 é";
    db.write(&alice(), vec![insert("n1", title, false, "alice")]).unwrap();
    assert_eq!(db.query(&alice(), "notes", None).unwrap().rows[0]["title"], Scalar::Text(title.into()));
}

struct TrimOrReject;

impl Hooks for TrimOrReject {
    fn before_create(&mut self, _collection: &str, mut row: Row) -> Result<Row, HookError> {
        let Some(Scalar::Text(title)) = row.get("title").cloned() else { return Ok(row) };
        if title.trim().is_empty() {
            return Err(HookError::Rejected("A note needs a title".into()));
        }
        row.insert("title".into(), Scalar::Text(title.trim().to_string()));
        Ok(row)
    }
    fn before_update(&mut self, _collection: &str, new: Row, _old: &Row) -> Result<Row, HookError> {
        Ok(new)
    }
}

#[test]
fn a_hook_can_change_the_row_or_reject_the_write() {
    let dir = tempfile::tempdir().unwrap();
    let (db, _) = open_recording(dir.path(), Box::new(|| Box::new(TrimOrReject)));
    db.write(&alice(), vec![insert("n1", "  padded  ", false, "alice")]).unwrap();
    assert_eq!(db.query(&alice(), "notes", None).unwrap().rows[0]["title"], Scalar::Text("padded".into()));
    let error = db.write(&alice(), vec![insert("n2", "   ", false, "alice")]).unwrap_err();
    assert_eq!(error.code(), "hook_rejected");
    assert!(matches!(error, WriteError::HookRejected(message) if message == "A note needs a title"));
}

#[test]
fn a_hooks_result_is_stored_with_no_second_rule_check() {
    struct StealOwner;
    impl Hooks for StealOwner {
        fn before_create(&mut self, _c: &str, mut row: Row) -> Result<Row, HookError> {
            row.insert("owner".into(), Scalar::Text("bob".into()));
            Ok(row)
        }
        fn before_update(&mut self, _c: &str, new: Row, _old: &Row) -> Result<Row, HookError> {
            Ok(new)
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let (db, _) = open_recording(dir.path(), Box::new(|| Box::new(StealOwner)));
    // A hook is full-trust server code (the overall design, "Packages: full trust"): the rule runs on the
    // client's row before the hook, and the hook's result is stored. The test fixes this behaviour.
    db.write(&alice(), vec![insert("n1", "x", false, "alice")]).unwrap();
    assert_eq!(db.query(&bob(), "notes", None).unwrap().rows[0]["owner"], Scalar::Text("bob".into()));
}
```

Run: `cargo test -p ferrobase-data --test database`
Expected: FAIL to compile (`Op` is not defined).

- [ ] **Step 2: Write `capture.rs`**

Purpose: on the writer connection, record each row change that SQLite makes, with the old and the new values.

- Read the rusqlite docs for `Connection::preupdate_hook` at the pinned version first.
- The hook closure gets the action (insert, update, delete), the table name, and accessors for the old and the new column values by index. It pushes `RawChange { table: String, old: Option<Vec<Scalar>>, new: Option<Vec<Scalar>> }` into an `Arc<Mutex<Vec<RawChange>>>`. It ignores a table whose name starts with `_`.
- The hook does nothing else: no SQL, no allocation beyond the value copies.
- `fn to_changes(raw: Vec<RawChange>, schema: &Schema, columns: &BTreeMap<String, Vec<String>>) -> Vec<Change>` maps each value list to a `Row` with the column order of the table (read one time at start with `PRAGMA table_info`), and converts `bool` fields to `Scalar::Bool`.

- [ ] **Step 3: Write the write path in `database.rs`**

The writer thread loop, for a `Write { user, ops, reply }` command:

```rust
fn apply(tx: &rusqlite::Transaction, schema: &Schema, hooks: &mut dyn Hooks, user: &User, op: Op) -> Result<(), WriteError> {
    match op {
        Op::Insert { collection, row } => {
            let spec = schema.collections.get(&collection).ok_or_else(|| WriteError::UnknownCollection(collection.clone()))?;
            check_types(&collection, spec, &row, true)?;
            allow(&collection, "create", spec.rules.create.as_ref(), &row, user)?;
            let row = hooks.before_create(&collection, row).map_err(hook_error)?;
            check_types(&collection, spec, &row, true)?; // a hook's result is checked again
            insert_row(tx, &collection, spec, &row)
        }
        Op::Update { collection, id, set } => {
            let spec = schema.collections.get(&collection).ok_or_else(|| WriteError::UnknownCollection(collection.clone()))?;
            let old = read_row(tx, &collection, spec, &id)?.ok_or_else(|| WriteError::NotFound { collection: collection.clone(), id: id.clone() })?;
            allow(&collection, "update", spec.rules.update.as_ref(), &old, user)?;
            check_types(&collection, spec, &set, false)?;
            let mut new = old.clone();
            new.extend(set);
            let new = hooks.before_update(&collection, new, &old).map_err(hook_error)?;
            check_types(&collection, spec, &new, true)?;
            update_row(tx, &collection, spec, &id, &new)
        }
        Op::Delete { collection, id } => {
            let spec = schema.collections.get(&collection).ok_or_else(|| WriteError::UnknownCollection(collection.clone()))?;
            let old = read_row(tx, &collection, spec, &id)?.ok_or_else(|| WriteError::NotFound { collection: collection.clone(), id: id.clone() })?;
            allow(&collection, "delete", spec.rules.delete.as_ref(), &old, user)?;
            delete_row(tx, &collection, &id)
        }
    }
}
```

- `allow` returns `RuleDenied` when the rule is absent or `rule.eval(row, user)` is false.
- `check_types`: each key is a field of the collection (not `_version`, and `id` cannot be in an update's `set`); each value has the field's type or is null; with `complete = true` every field is present. The message names the field: `field "title" must be text`.
- `insert_row` builds `INSERT INTO "<collection>" (<fields>) VALUES (?, …)` from the schema's field list and binds the values. A primary-key violation becomes `Conflict`.
- `update_row` sets every field and `_version = _version + 1`.
- For the whole batch: `BEGIN IMMEDIATE`; clear the capture buffer; apply each op; on the first error roll back, clear the buffer, and reply with the error. On success: `UPDATE _meta SET value = value + 1 WHERE key = 'seq' RETURNING value`, commit, take the buffer, build the `Commit`, call `on_commit(Arc::new(commit))`, and reply with the sequence number.
- `Options::default()` uses `NoHooks` and an `on_commit` that does nothing.

Run: `cargo test -p ferrobase-data`
Expected: PASS, all tests.

- [ ] **Step 4: Commit**

```bash
git add crates/ferrobase-data
git commit -m "feat(data): record writes with rules, type checks, hooks, and a change feed from the preupdate hook"
```

---

### Task 5: Hooks in QuickJS

**Files:**
- Create: `crates/ferrobase-js/Cargo.toml`, `src/lib.rs`, `tests/hooks.rs`

**Interfaces:**
- Consumes: `ferrobase_data::{Hooks, HookError, Row, Scalar}`.
- Produces: `pub struct HookRuntime` with `pub fn new(bundle: &str, limit: std::time::Duration) -> anyhow::Result<HookRuntime>`; `impl ferrobase_data::Hooks for HookRuntime`. The bundle is a script that sets `globalThis.__ferrobaseHooks = { <collection>: { beforeCreate?, beforeUpdate? } }`.

- [ ] **Step 1: Write the failing tests**

`tests/hooks.rs`:
```rust
use std::time::{Duration, Instant};

use ferrobase_data::{HookError, Hooks, Row, Scalar};
use ferrobase_js::HookRuntime;

const BUNDLE: &str = r#"
globalThis.__ferrobaseHooks = {
    notes: {
        beforeCreate(row) {
            const title = row.title.trim()
            if (!title) throw new Error('A note needs a title')
            return { ...row, title }
        },
        beforeUpdate(row, old) {
            return { ...row, title: row.title + ' (was ' + old.title + ')' }
        },
    },
    loops: {
        beforeCreate(row) {
            for (;;) {}
        },
    },
    broken: {
        beforeCreate(row) {
            return 5
        },
    },
}
"#;

fn row(title: &str) -> Row {
    [
        ("id".to_string(), Scalar::Text("n1".into())),
        ("title".to_string(), Scalar::Text(title.into())),
        ("private".to_string(), Scalar::Bool(true)),
        ("count".to_string(), Scalar::Int(3)),
        ("score".to_string(), Scalar::Real(1.5)),
        ("nothing".to_string(), Scalar::Null),
    ]
    .into()
}

fn runtime() -> HookRuntime {
    HookRuntime::new(BUNDLE, Duration::from_millis(100)).unwrap()
}

#[test]
fn a_hook_changes_the_row_and_each_value_type_survives() {
    let result = runtime().before_create("notes", row("  hello  ")).unwrap();
    assert_eq!(result["title"], Scalar::Text("hello".into()));
    assert_eq!(result["private"], Scalar::Bool(true));
    assert_eq!(result["count"], Scalar::Int(3));
    assert_eq!(result["score"], Scalar::Real(1.5));
    assert_eq!(result["nothing"], Scalar::Null);
}

#[test]
fn a_thrown_error_rejects_with_its_message() {
    let error = runtime().before_create("notes", row("   ")).unwrap_err();
    assert!(matches!(error, HookError::Rejected(message) if message == "A note needs a title"));
}

#[test]
fn before_update_gets_the_new_and_the_old_row() {
    let result = runtime().before_update("notes", row("new"), &row("old")).unwrap();
    assert_eq!(result["title"], Scalar::Text("new (was old)".into()));
}

#[test]
fn a_collection_with_no_hook_returns_the_row_unchanged() {
    assert_eq!(runtime().before_create("other", row("x")).unwrap(), row("x"));
}

/// Review Focus 2.
#[test]
fn an_endless_hook_stops_at_the_time_limit_and_the_runtime_still_works() {
    let mut runtime = runtime();
    let started = Instant::now();
    let error = runtime.before_create("loops", row("x")).unwrap_err();
    assert!(matches!(error, HookError::Timeout));
    assert!(started.elapsed() < Duration::from_millis(1000), "{:?}", started.elapsed());
    assert_eq!(runtime.before_create("notes", row(" ok ")).unwrap()["title"], Scalar::Text("ok".into()));
}

#[test]
fn a_hook_that_returns_a_non_object_is_rejected_with_a_clear_message() {
    let error = runtime().before_create("broken", row("x")).unwrap_err();
    assert!(matches!(error, HookError::Rejected(message) if message.contains("must return the row")));
}

#[test]
fn a_bundle_with_a_syntax_error_fails_at_load() {
    assert!(HookRuntime::new("this is not javascript", Duration::from_millis(100)).is_err());
}
```

Run: `cargo test -p ferrobase-js`
Expected: FAIL to compile.

- [ ] **Step 2: Implement `HookRuntime`**

- `Cargo.toml`: dependencies `anyhow`, `rquickjs`, `serde_json`, `ferrobase-data = { path = "../ferrobase-data" }`.
- `new`: create `rquickjs::Runtime` and `Context::full`; set a memory limit of 64 MB; set the interrupt handler (read the rquickjs docs for `Runtime::set_interrupt_handler`) to return `true` when `Instant::now()` is past a deadline held in a shared `Arc<Mutex<Option<Instant>>>`; define `console.log` to write to stderr with the prefix `[hook]`; evaluate the bundle. The spike's `tailwind_probe.rs` shows `Runtime::new`, `Context::full`, `ctx.eval` and `Function::new`.
- A hook call, for `before_create(collection, row)`:
  1. Set the deadline to now + `limit`.
  2. In `context.with`: evaluate a small fixed script that takes the collection name, the hook name and the row as JSON text, and returns JSON text:
     ```js
     (collection, hook, rowJson, oldJson) => {
         const fn = globalThis.__ferrobaseHooks?.[collection]?.[hook]
         if (typeof fn !== 'function') return rowJson
         const result = fn(JSON.parse(rowJson), oldJson === null ? undefined : JSON.parse(oldJson))
         if (result === null || typeof result !== 'object' || Array.isArray(result)) {
             throw new Error(`${collection}.${hook} must return the row (an object)`)
         }
         return JSON.stringify(result)
     }
     ```
     The row goes through JSON, so no value is ever part of script text.
  3. Clear the deadline.
  4. Map the result: JSON text → `Row` (a JSON number with no fraction that fits `i64` is `Int`, else `Real`); an exception while the deadline had passed → `HookError::Timeout`; any other exception → `HookError::Rejected(message)` with the JS error's `message`.
- After a timeout the runtime must still work: the test proves it. If QuickJS leaves the context unusable, create a new context from the stored bundle.

Run: `cargo test -p ferrobase-js`
Expected: PASS, 7 tests.

- [ ] **Step 3: Measure the cost of a hook call**

Add an ignored test `empty_hook_cost` that calls `before_create("other", row)` 10,000 times and prints the mean time. Run it with `cargo test -p ferrobase-js --release -- --ignored --nocapture` and put the number in the commit message. The spec lists this as an open risk.

- [ ] **Step 4: Commit**

```bash
git add crates/ferrobase-js Cargo.lock
git commit -m "feat(js): QuickJS hook runtime with a time limit (empty hook: <N> µs)"
```

---

### Task 6: Protocol types and subscription matching

**Files:**
- Create: `crates/ferrobase-sync/Cargo.toml`, `src/lib.rs`, `src/protocol.rs`, `src/matching.rs`

**Interfaces:**
- Consumes: `ferrobase_data::{Change, Expr, Row, User}`.
- Produces:
  - `pub enum ClientMessage { Hello { user_id: String }, Sub { id: String, collection: String, r#where: Option<Expr> }, Unsub { id: String }, Write { id: String, ops: Vec<WriteOp> } }` (JSON tag field `t`, camelCase fields)
  - `pub enum WriteOp { Insert { collection, row }, Update { collection, id, set }, Delete { collection, id } }` (JSON tag field `op`) with `impl From<WriteOp> for ferrobase_data::Op`
  - `pub enum ServerMessage { Ready { seq }, Snapshot { sub, rows, seq }, Change { sub, seq, event: Event, row: Option<Row>, id: Option<String> }, Commit { seq }, WriteResult { id, ok, seq: Option<u64>, error: Option<ErrorBody> }, Error { code, message, id: Option<String> } }`
  - `pub enum Event { Insert, Update, Delete }`
  - `pub struct ErrorBody { pub code: String, pub message: String }`
  - `pub fn event_for(read_rule: Option<&Expr>, filter: Option<&Expr>, user: &User, change: &Change) -> Option<(Event, Option<Row>, String)>` — the event, the row to send, and the row id.

- [ ] **Step 1: Write the failing tests**

In `src/protocol.rs`:
```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_messages_parse_from_the_documented_json() {
        let hello: ClientMessage = serde_json::from_str(r#"{"t":"hello","userId":"alice"}"#).unwrap();
        assert!(matches!(hello, ClientMessage::Hello { user_id } if user_id == "alice"));
        let sub: ClientMessage = serde_json::from_str(r#"{"t":"sub","id":"s1","collection":"notes","where":null}"#).unwrap();
        assert!(matches!(sub, ClientMessage::Sub { r#where: None, .. }));
        let write: ClientMessage = serde_json::from_str(
            r#"{"t":"write","id":"w1","ops":[{"op":"insert","collection":"notes","row":{"id":"n1"}},{"op":"update","collection":"notes","id":"n1","set":{"title":"x"}},{"op":"delete","collection":"notes","id":"n1"}]}"#,
        )
        .unwrap();
        assert!(matches!(write, ClientMessage::Write { ops, .. } if ops.len() == 3));
    }

    #[test]
    fn server_messages_serialize_to_the_documented_json() {
        let commit = serde_json::to_string(&ServerMessage::Commit { seq: 7 }).unwrap();
        assert_eq!(commit, r#"{"t":"commit","seq":7}"#);
        let failed = ServerMessage::WriteResult {
            id: "w1".into(),
            ok: false,
            seq: None,
            error: Some(ErrorBody { code: "rule_denied".into(), message: "no".into() }),
        };
        assert_eq!(serde_json::to_string(&failed).unwrap(), r#"{"t":"writeResult","id":"w1","ok":false,"error":{"code":"rule_denied","message":"no"}}"#);
        let delete = ServerMessage::Change { sub: "s1".into(), seq: 3, event: Event::Delete, row: None, id: Some("n1".into()) };
        assert_eq!(serde_json::to_string(&delete).unwrap(), r#"{"t":"change","sub":"s1","seq":3,"event":"delete","id":"n1"}"#);
    }
}
```

In `src/matching.rs`:
```rust
#[cfg(test)]
mod tests {
    use ferrobase_data::{Change, Expr, Row, Scalar, User};

    use super::*;
    use crate::protocol::Event;

    fn note(private: bool, owner: &str, title: &str) -> Row {
        [
            ("id".to_string(), Scalar::Text("n1".into())),
            ("title".to_string(), Scalar::Text(title.into())),
            ("private".to_string(), Scalar::Bool(private)),
            ("owner".to_string(), Scalar::Text(owner.into())),
        ]
        .into()
    }

    fn read_rule() -> Expr {
        serde_json::from_str(r#"{"or":[{"eq":[{"field":"private"},{"value":false}]},{"eq":[{"field":"owner"},{"user":"id"}]}]}"#).unwrap()
    }

    fn change(old: Option<Row>, new: Option<Row>) -> Change {
        Change { collection: "notes".into(), old, new }
    }

    fn bob() -> User {
        User { id: "bob".into() }
    }

    #[test]
    fn a_new_visible_row_is_an_insert_and_a_new_hidden_row_is_nothing() {
        let rule = read_rule();
        let visible = event_for(Some(&rule), None, &bob(), &change(None, Some(note(false, "alice", "a"))));
        assert!(matches!(visible, Some((Event::Insert, Some(_), id)) if id == "n1"));
        assert!(event_for(Some(&rule), None, &bob(), &change(None, Some(note(true, "alice", "a")))).is_none());
    }

    /// Review Focus 3.
    #[test]
    fn an_update_that_hides_a_row_is_a_delete_and_one_that_shows_it_is_an_insert() {
        let rule = read_rule();
        let hidden = event_for(Some(&rule), None, &bob(), &change(Some(note(false, "alice", "a")), Some(note(true, "alice", "a"))));
        assert!(matches!(hidden, Some((Event::Delete, None, id)) if id == "n1"));
        let shown = event_for(Some(&rule), None, &bob(), &change(Some(note(true, "alice", "a")), Some(note(false, "alice", "a"))));
        assert!(matches!(shown, Some((Event::Insert, Some(_), _))));
    }

    #[test]
    fn an_update_of_a_visible_row_is_an_update_and_of_a_hidden_row_is_nothing() {
        let rule = read_rule();
        let update = event_for(Some(&rule), None, &bob(), &change(Some(note(false, "alice", "a")), Some(note(false, "alice", "b"))));
        assert!(matches!(update, Some((Event::Update, Some(row), _)) if row["title"] == Scalar::Text("b".into())));
        assert!(event_for(Some(&rule), None, &bob(), &change(Some(note(true, "alice", "a")), Some(note(true, "alice", "b")))).is_none());
    }

    #[test]
    fn a_deleted_visible_row_is_a_delete() {
        let rule = read_rule();
        assert!(matches!(event_for(Some(&rule), None, &bob(), &change(Some(note(false, "alice", "a")), None)), Some((Event::Delete, None, _))));
    }

    #[test]
    fn the_filter_and_the_rule_must_both_match() {
        let rule = read_rule();
        let filter: Expr = serde_json::from_str(r#"{"eq":[{"field":"title"},{"value":"a"}]}"#).unwrap();
        let leaves_filter = event_for(Some(&rule), Some(&filter), &bob(), &change(Some(note(false, "alice", "a")), Some(note(false, "alice", "b"))));
        assert!(matches!(leaves_filter, Some((Event::Delete, None, _))));
    }

    #[test]
    fn a_collection_with_no_read_rule_gives_no_event() {
        assert!(event_for(None, None, &bob(), &change(None, Some(note(false, "alice", "a")))).is_none());
    }
}
```

Run: `cargo test -p ferrobase-sync`
Expected: FAIL to compile.

- [ ] **Step 2: Write `protocol.rs` and `matching.rs`**

`protocol.rs`: the enums in "Produces", with `#[serde(tag = "t", rename_all = "camelCase")]` on the message enums, `#[serde(rename_all = "camelCase")]` on struct variants, `#[serde(tag = "op", rename_all = "lowercase")]` on `WriteOp`, `#[serde(rename_all = "lowercase")]` on `Event`, and `#[serde(skip_serializing_if = "Option::is_none")]` on each `Option` field of `ServerMessage`.

`matching.rs`:
```rust
//! Which event, if any, a change is for one subscription.
use ferrobase_data::{Change, Expr, Row, Scalar, User};

use crate::protocol::Event;

fn visible(read_rule: Option<&Expr>, filter: Option<&Expr>, user: &User, row: &Row) -> bool {
    // no read rule denies; a filter has no user values, so the user is passed for the rule only
    read_rule.is_some_and(|rule| rule.eval(row, user)) && filter.is_none_or(|f| f.eval(row, user))
}

fn id_of(row: &Row) -> String {
    match row.get("id") {
        Some(Scalar::Text(id)) => id.clone(),
        _ => String::new(),
    }
}

pub fn event_for(read_rule: Option<&Expr>, filter: Option<&Expr>, user: &User, change: &Change) -> Option<(Event, Option<Row>, String)> {
    let before = change.old.as_ref().is_some_and(|row| visible(read_rule, filter, user, row));
    let after = change.new.as_ref().is_some_and(|row| visible(read_rule, filter, user, row));
    match (before, after) {
        (false, true) => change.new.clone().map(|row| (Event::Insert, Some(row.clone()), id_of(&row))),
        (true, true) => change.new.clone().map(|row| (Event::Update, Some(row.clone()), id_of(&row))),
        (true, false) => change.old.as_ref().map(|row| (Event::Delete, None, id_of(row))),
        (false, false) => None,
    }
}
```

Run: `cargo test -p ferrobase-sync`
Expected: PASS, 8 tests.

- [ ] **Step 3: Commit**

```bash
git add crates/ferrobase-sync Cargo.lock
git commit -m "feat(sync): protocol messages and subscription matching"
```

---

### Task 7: WebSocket server

**Files:**
- Create: `crates/ferrobase-sync/src/server.rs`, `tests/protocol.rs`
- Modify: `crates/ferrobase-sync/src/lib.rs`, `Cargo.toml`

**Interfaces:**
- Consumes: Tasks 4 and 6.
- Produces:
  - `pub struct Hub` — `pub fn new() -> Arc<Hub>`; `pub fn on_commit(&self) -> Box<dyn Fn(Arc<Commit>) + Send>` (give it to `ferrobase_data::Options`); `pub fn attach(self: &Arc<Self>, database: Arc<Database>)`.
  - `pub fn router(hub: Arc<Hub>) -> axum::Router` with the route `GET /ws`.

- [ ] **Step 1: Write the failing protocol tests**

`tests/protocol.rs` starts a real server on a free port with a temporary database, and uses a WebSocket client (`tokio-tungstenite` as a dev-dependency). Helpers:

```rust
struct Client { /* the socket */ }
impl Client {
    async fn connect(port: u16, user: &str) -> Client;          // sends hello, waits for ready
    async fn send(&mut self, json: serde_json::Value);
    async fn next(&mut self) -> serde_json::Value;                // the next message, 2 s time limit, panics on none
    async fn expect_none(&mut self, wait: Duration);              // panics if a message comes
    async fn write(&mut self, id: &str, ops: serde_json::Value) -> serde_json::Value; // sends, returns the writeResult
}
async fn start(hooks: ferrobase_data::HooksFactory) -> (u16, tempfile::TempDir);
```

`start` uses the schema and the migration of `ferrobase-data/tests/database.rs` (copy the two constants), binds `127.0.0.1:0`, and serves `router(hub)`.

Tests (each `#[tokio::test]`):

1. `a_message_before_hello_gets_not_ready`: a raw socket sends `sub`; expect `{"t":"error","code":"not_ready",…}` and the connection stays open (a `hello` then gets `ready`).
2. `subscribe_gives_a_snapshot_with_the_sequence_number`: Alice writes one note; Bob subscribes; expect `snapshot` with 1 row and `seq: 1`.
3. `a_write_reaches_another_subscriber_then_a_commit`: Bob subscribes (snapshot, seq 0). Alice inserts. Bob gets `change` (`insert`, `seq: 1`, the row) and then `commit` (`seq: 1`). Alice gets `writeResult` (`ok: true`, `seq: 1`) and `commit` (`seq: 1`).
4. `a_connection_with_no_matching_subscription_still_gets_the_commit`: Bob has no subscription; Alice inserts; Bob gets only `commit` `seq: 1`.
5. `a_private_note_is_hidden_then_shown_then_hidden` (Review Focus 3): Bob subscribes. Alice inserts a private note: Bob gets `commit` only. Alice updates `private` to false: Bob gets `change` `insert`. Alice updates to true: Bob gets `change` `delete` with the `id`.
6. `a_filter_limits_a_subscription`: Bob subscribes with `{"eq":[{"field":"title"},{"value":"a"}]}`; Alice inserts titles `a` and `b`; Bob gets one `insert`.
7. `a_rejected_write_gives_a_code_and_sends_no_change`: Alice inserts a note with owner `bob`: `writeResult` `ok: false`, `error.code: "rule_denied"`; Bob (subscribed) gets nothing in 300 ms.
8. `bad_messages_get_an_error_and_the_connection_stays_open` (Review Focus 4): in order, on one connection: text that is not JSON → `error` `invalid_message`; `sub` on collection `nope` → `error` `unknown_collection` with `id`; `sub` with `where` `{"eq":[{"field":"owner"},{"user":"id"}]}` → `error` `invalid_expression`; `sub` with an unknown field → `invalid_expression`; then a valid `sub` → `snapshot`.
9. `an_endless_hook_fails_one_write_and_the_next_one_works` (Review Focus 2): start with a `HookRuntime` whose `notes.beforeCreate` loops when the title is `loop`. A write with that title → `hook_timeout`. A write with another title → `ok: true`.
10. `unsubscribe_stops_changes`: Bob subscribes, unsubscribes; Alice inserts; Bob gets `commit` only.
11. `a_snapshot_and_later_changes_do_not_overlap`: Alice inserts 50 notes one by one while Bob subscribes in the middle; the ids of Bob's snapshot rows plus the ids of his `insert` changes are exactly the 50 ids, with no id two times.

Run: `cargo test -p ferrobase-sync --test protocol`
Expected: FAIL to compile.

- [ ] **Step 2: Implement `server.rs`**

Read the axum docs for `WebSocketUpgrade` at the pinned version first.

Structure:

- `Hub` holds `connections: Mutex<HashMap<u64, tokio::sync::mpsc::UnboundedSender<Arc<Commit>>>>` and, after `attach`, the `Arc<Database>`.
- `on_commit` returns a closure that sends the commit to every connection's channel. It runs on the writer thread, so it only sends.
- One task for each connection, which handles one thing at a time, in arrival order:
  ```rust
  loop {
      tokio::select! {
          message = socket.recv() => { /* parse; handle hello, sub, unsub, write */ }
          Some(commit) = commits.recv() => { /* send changes for each subscription, then Commit */ }
      }
  }
  ```
- Connection state: `user: Option<User>`, `subscriptions: HashMap<String, Subscription { collection, filter, snapshot_seq }>`.
- `sub`: validate (collection exists, `where` passes `check(fields, false)`), run `database.query` with `tokio::task::spawn_blocking`, store the subscription with `snapshot_seq = snapshot.seq`, send `snapshot`.
- A commit: for each subscription on a changed collection with `snapshot_seq < commit.seq`, call `event_for` for each change and send the `change`. Then send `commit`. Because the task handles one thing at a time, a commit that arrives while a `sub` waits for its query stays in the channel and is handled after the snapshot is sent; the `snapshot_seq` check drops what the snapshot already has. Test 11 proves this.
- `write`: `spawn_blocking(database.write(user, ops))`; send `writeResult` with `seq`, or with `error { code: error.code(), message: error.to_string() }`. Do not wait for the write inside the `select!` arm in a way that stops commit handling for other connections: each connection has its own task, so a blocked connection only delays itself.
- A send error or a close frame ends the task and removes the connection from the hub.

Run: `cargo test -p ferrobase-sync`
Expected: PASS, all tests. Run the protocol tests 20 times in a loop (`for i in $(seq 20); do cargo test -p ferrobase-sync --test protocol -q || break; done`) to find an ordering fault; a failure in any run is a bug to fix, not a flake to ignore.

- [ ] **Step 3: Commit**

```bash
git add crates/ferrobase-sync Cargo.lock docs/specs/2026-11-30-thin-slice-design.md
git commit -m "feat(sync): WebSocket server with subscriptions, writes, and commit markers"
```

---

### Task 8: Web build and server-code bundle

**Files:**
- Create: `crates/ferrobase-build/Cargo.toml`, `src/lib.rs`, `src/web.rs`, `src/server_bundle.rs`, `tests/build.rs`, `tests/fixture/` (a tiny app for the test)
- Reference: `spike/crates/spike-build/src/web.rs`, `spike/crates/spike-build/src/uniwind_probe.rs` (the `bundle` function)

**Interfaces:**
- Produces:
  - `pub async fn build_web(app: &Path, out: &Path, minify: bool) -> anyhow::Result<WebOutput>` where `pub struct WebOutput { pub files: Vec<String>, pub warnings: Vec<String> }`. It writes `out/index.html` and `out/assets/*`.
  - `pub async fn build_server_bundle(app: &Path) -> anyhow::Result<String>` — one script that sets `globalThis.__ferrobaseHooks`, from every `packages/*/server.ts` of the app.

- [ ] **Step 1: Write the failing tests**

`tests/fixture/packages/notes/server.ts`:
```ts
import { defineHooks } from 'ferrobase:server'
import { clean } from './clean'

export default defineHooks({
    notes: {
        beforeCreate(row) {
            const title = clean(row.title)
            if (!title) throw new Error('A note needs a title')
            return { ...row, title }
        },
    },
})
```
`tests/fixture/packages/notes/clean.ts`:
```ts
export const clean = (text: string): string => text.trim()
```

`tests/build.rs`:
```rust
use std::path::Path;

#[tokio::test]
async fn the_server_bundle_is_one_script_that_defines_the_hooks() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture");
    let bundle = ferrobase_build::build_server_bundle(&fixture).await.unwrap();
    assert!(!bundle.contains("import "), "the bundle must have no import left");
    assert!(bundle.contains("__ferrobaseHooks"));
    // The bundle must run in the hook runtime: the cross-crate check.
    let mut runtime = ferrobase_js::HookRuntime::new(&bundle, std::time::Duration::from_millis(100)).unwrap();
    let row: ferrobase_data::Row = [
        ("id".to_string(), ferrobase_data::Scalar::Text("n1".into())),
        ("title".to_string(), ferrobase_data::Scalar::Text("  hi  ".into())),
    ]
    .into();
    use ferrobase_data::Hooks;
    assert_eq!(runtime.before_create("notes", row).unwrap()["title"], ferrobase_data::Scalar::Text("hi".into()));
}

#[tokio::test]
async fn an_app_with_no_server_file_gives_an_empty_hook_table() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("packages/empty")).unwrap();
    let bundle = ferrobase_build::build_server_bundle(dir.path()).await.unwrap();
    ferrobase_js::HookRuntime::new(&bundle, std::time::Duration::from_millis(100)).unwrap();
}

#[tokio::test]
async fn a_server_file_with_a_missing_import_fails_with_the_file_name() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("packages/bad")).unwrap();
    std::fs::write(dir.path().join("packages/bad/server.ts"), "import { x } from './nope'\nexport default {}\n").unwrap();
    let error = ferrobase_build::build_server_bundle(dir.path()).await.unwrap_err();
    assert!(format!("{error:#}").contains("nope"), "{error:#}");
}
```

The web build is tested with the example app in Task 9, because it needs the app's `node_modules`.

Run: `cargo test -p ferrobase-build`
Expected: FAIL to compile.

- [ ] **Step 2: Implement `server_bundle.rs`**

- A Rolldown build with a plugin that supplies two virtual modules:
  - `ferrobase:server` → `export const defineHooks = (hooks) => hooks`
  - the entry → one `import hooksN from '<abs path>/server.ts'` for each `packages/*/server.ts` (sorted), then `globalThis.__ferrobaseHooks = Object.assign({}, hooks0, hooks1, …)`.
- Options: `platform: Neutral`, `format: Iife`, no code splitting, TypeScript through Rolldown's own transform. Write to a temporary directory and read the file back, as the spike's `uniwind_probe::bundle` does.
- Missing exports are an error for this bundle: do not set `shim_missing_exports`, and turn an `UNRESOLVED_IMPORT` warning into an error that names the import.
- Two packages that define hooks for the same collection: fail with both package names (the entry checks key overlap at build time by reading nothing; do it at run time in the entry script with a thrown error, and test it with a second fixture package).

- [ ] **Step 3: Implement `web.rs`**

Move the spike's `web.rs` and keep these parts: the One entry with the route map, web platform extensions, the `react-native-web` alias, the env defines with the `process.env` fallback, One's `AsyncLocalStorage` replacement, the asset hook with absolute URLs, `write_html`. Remove: the uniwind resolver rules, the CSS hook, React Compiler, `shim_missing_exports` for files outside `node_modules` (keep it for `node_modules` only if One's packages need it; record what you find).

Changes from the spike:
- Return warnings in `WebOutput`; do not print them.
- `ONE_APP_NAME` comes from the app's `package.json` `name`, not a constant.
- Each function has a doc comment that names the One or Vite behaviour that it ports.

Run: `cargo test -p ferrobase-build`
Expected: PASS, 3 tests (4 with the overlap test).

- [ ] **Step 4: Commit**

```bash
git add crates/ferrobase-build Cargo.lock
git commit -m "feat(build): server-code bundle and the web SPA build, from the spike"
```

---

### Task 9: The binary and the example app's server side

**Files:**
- Create: `crates/ferrobase/src/app.rs`, `src/http.rs`; `example/package.json`, `example/pnpm-workspace.yaml`, `example/vite.config.ts`, `example/tsconfig.json`, `example/app/_layout.tsx`, `example/app/index.tsx` (a placeholder screen with the text `Notes`), `example/packages/notes/schema.json`, `example/packages/notes/migrations/0001_notes.sql`, `example/packages/notes/server.ts`
- Modify: `crates/ferrobase/src/main.rs`, `Cargo.toml`

**Interfaces:**
- Consumes: Tasks 4, 5, 7, 8.
- Produces: `ferrobase build --app <dir> --out <dir>`; `ferrobase serve --app <dir> --data <dir> --port <n> --insecure-dev-auth`. `serve` prints one JSON line when it is ready: `{"event":"ready","url":"http://127.0.0.1:<port>","seq":<n>}`.

- [ ] **Step 1: Write the example app's package**

`example/packages/notes/schema.json`: the JSON of the spec, section 5.

`example/packages/notes/migrations/0001_notes.sql`:
```sql
CREATE TABLE notes (
    id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    private INTEGER NOT NULL,
    owner TEXT NOT NULL,
    _version INTEGER NOT NULL DEFAULT 1
);
```

`example/packages/notes/server.ts`: the code of the spec, section 8.

`example/package.json`: name `ferrobase-example`, private, `"type": "module"`; dependencies as in `spike/fixture/package.json` without Reanimated, worklets, lodash, uniwind and Tailwind; plus `"@tanstack/react-db"` and `"@ferrobase/client": "link:../client"` (added in Task 10; leave them out until then). `example/pnpm-workspace.yaml`:
```yaml
nodeLinker: hoisted
packages: []
overrides:
    rolldown: 1.3.3
```
`example/vite.config.ts`: the One plugin with `web: { defaultRenderMode: 'spa' }` and `native.app.name: 'FerrobaseExample'`. (The file is for One's own tools and types; `ferrobase build` does not read it.)

Run `cd example && pnpm install`.

- [ ] **Step 2: Write the failing integration test**

Dev-dependencies of `crates/ferrobase`: `ureq = "2"`, `serde_json`, `tempfile`, and `ferrobase-sync` with its `test-support` feature.

`crates/ferrobase/tests/serve.rs`:
```rust
//! Starts the real binary on the example app and talks to it.
use std::{io::{BufRead, BufReader}, process::{Child, Command, Stdio}};

struct Server {
    child: Child,
    url: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

fn start() -> (Server, tempfile::TempDir) {
    let data = tempfile::tempdir().unwrap();
    let example = concat!(env!("CARGO_MANIFEST_DIR"), "/../../example");
    let mut child = Command::new(env!("CARGO_BIN_EXE_ferrobase"))
        .args(["serve", "--app", example, "--data", data.path().to_str().unwrap(), "--port", "0", "--insecure-dev-auth"])
        // no Node on PATH: the build inside `serve` must not need it
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let ready: serde_json::Value = serde_json::from_str(&line).expect(&line);
    assert_eq!(ready["event"], "ready");
    (Server { child, url: ready["url"].as_str().unwrap().to_string() }, data)
}

#[test]
fn serve_gives_the_spa_for_a_route_and_404_for_a_missing_file() {
    let (server, _data) = start();
    let index = ureq::get(&format!("{}/", server.url)).call().unwrap().into_string().unwrap();
    assert!(index.contains("<script type=\"module\""));
    let route = ureq::get(&format!("{}/some/route", server.url)).call().unwrap().into_string().unwrap();
    assert_eq!(route, index);
    let missing = ureq::get(&format!("{}/assets/nope.js", server.url)).call();
    assert!(matches!(missing, Err(ureq::Error::Status(404, _))));
}

#[test]
fn serve_refuses_to_start_without_the_insecure_flag() {
    let output = Command::new(env!("CARGO_BIN_EXE_ferrobase"))
        .args(["serve", "--app", concat!(env!("CARGO_MANIFEST_DIR"), "/../../example"), "--data", "/tmp/unused", "--port", "0"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--insecure-dev-auth"));
}

#[test]
fn a_write_through_the_websocket_runs_the_typescript_hook() {
    let (server, _data) = start();
    // Use the Client helper of ferrobase-sync's protocol test (move it to a shared `test-support` module of ferrobase-sync
    // behind a `test-support` feature, and depend on it here as a dev-dependency).
    // 1. alice inserts a note with the title "  padded  " → ok.
    // 2. alice subscribes → the snapshot's row has the title "padded".
    // 3. alice inserts a note with the title "   " → hook_rejected, message "A note needs a title".
}
```

Write test 3 in full with the shared `Client` helper; the comment lists its three steps.

Run: `cargo test -p ferrobase --test serve`
Expected: FAIL (the `serve` command does not exist).

- [ ] **Step 3: Implement `app.rs`, `http.rs` and the CLI**

- `app.rs`: `pub struct App { pub dir: PathBuf, pub schema: Schema, pub packages: Vec<Package> }`, `pub struct Package { pub name: String, pub dir: PathBuf }`. `App::load(dir)` lists `packages/*` in name order, reads each `schema.json`, and merges the schemas. A package with no `schema.json` has no collections.
- `serve`:
  1. Refuse without `--insecure-dev-auth`: `error: the thin slice has no authentication. Start with --insecure-dev-auth to accept an unverified user id from each client. Do not use it outside development.`
  2. Load the app. Build the server bundle and the web build (to `<data>/web`).
  3. Open the database with `hooks` = a factory that makes `HookRuntime::new(&bundle, 100 ms)` and `on_commit` = `hub.on_commit()`.
  4. Run each package's migrations.
  5. Serve: the sync router at `/ws`; all other paths from `<data>/web`, with `index.html` for a path with no extension and 404 for a missing file (the spike's `serve.rs` rule). Bind `127.0.0.1:<port>`; port 0 takes a free port.
  6. Print the ready line and flush stdout.
- `build`: steps 2 only, to `--out`.
- Use `clap` for arguments. Each error goes to stderr as `error: <message>` and exit code 1.

Run: `cargo test --workspace`
Expected: PASS.

- [ ] **Step 4: Commit**

```bash
git add crates/ferrobase example Cargo.lock
git commit -m "feat: ferrobase serve and build, and the example app's notes package"
```

---

### Task 10: Client package and the TanStack DB collection

**Files:**
- Create: `client/package.json`, `client/tsconfig.json`, `client/vitest.config.ts`, `client/src/index.ts`, `src/protocol.ts`, `src/connection.ts`, `src/collection.ts`, `client/tests/server.ts`, `tests/connection.test.ts`, `tests/collection.test.ts`

**Interfaces:**
- Consumes: the protocol of Task 7; the binary of Task 9.
- Produces:
  - `connect(options: { url: string; userId: string }): Connection`
  - `interface Connection { subscribe(collection: string, where: Expr | null, handlers: SubscriptionHandlers): () => void; write(ops: WriteOp[]): Promise<void>; status(): 'connecting' | 'open' | 'closed'; close(): void }` — `write` resolves when the write is settled (a `commit` with a sequence number at or above the `writeResult`'s), and rejects with a `FerrobaseError` (`code`, `message`).
  - `interface SubscriptionHandlers { onSnapshot(rows: Row[]): void; onInsert(row: Row): void; onUpdate(row: Row): void; onDelete(id: string): void }`
  - `ferrobaseCollection<T extends { id: string }>(options: { connection: Connection; collection: string }): CollectionConfig<T>` for TanStack DB's `createCollection`.

- [ ] **Step 1: Read the TanStack DB docs before any code**

Read, at the version that `pnpm add @tanstack/db` installs:
- `https://tanstack.com/db/latest/docs/guides/collection-options-creator`
- `https://tanstack.com/db/latest/docs/reference/type-aliases/LoadSubsetOptions`
- The Electric collection's source in `node_modules/@tanstack/electric-db-collection`, as the reference for `syncMode: 'on-demand'`, `loadSubset`, and "resolve the mutation handler only after the write is in the sync stream".

Write the answers to these 4 questions at the top of `client/src/collection.ts` as a comment, with the doc URL for each:
1. What does `sync` receive, and which calls put rows in the collection?
2. What does `loadSubset` receive, and when must its promise resolve?
3. How does a mutation handler report failure so that the optimistic change is reverted?
4. How is a `where` expression of TanStack DB shaped, and which operators can the slice translate to the Ferrobase tree (`eq`, `ne`, `lt`, `lte`, `gt`, `gte`, `and`, `or`, `not`)? An operator that the slice cannot translate must fail with an error that names it, not be dropped.

- [ ] **Step 2: Write the test server helper**

`client/tests/server.ts`: `startServer(): Promise<{ url: string; wsUrl: string; stop(): Promise<void>; restart(): Promise<void> }>`. It spawns `../target/release/ferrobase serve --app ../example --data <temporary dir> --port 0 --insecure-dev-auth`, reads the ready line, and on `restart` stops the process and starts it again with the same data directory and the same port.

- [ ] **Step 3: Write the failing tests**

`client/tests/connection.test.ts` (vitest; each test starts its own server):
1. `a subscription gets a snapshot and then inserts from another connection`.
2. `write resolves only after the change is in the stream`: Alice subscribes; after `await connection.write([insert])`, the row is already in the rows that `onInsert` collected. No wait after the `await`.
3. `a rejected write rejects with the server's code`: an insert with a blank title rejects with `code === 'hook_rejected'` and `message === 'A note needs a title'`.
4. `after a server restart the connection opens again and subscribes again` (Review Focus 5): Alice subscribes; the server restarts; another connection inserts a note; Alice's handlers get a new snapshot or an insert that has the note, with no call from the test.
5. `a write while the connection is closed waits and then goes through` — or rejects with `code === 'offline'`. The slice has no offline queue: it must reject with `offline`. Write the test for that.

`client/tests/collection.test.ts`:
1. `a live query shows rows and updates when another user writes`: make two collections (Alice, Bob) with `createCollection(ferrobaseCollection(...))`; run a live query on Bob's; insert through Alice's; Bob's query result has the row.
2. `an optimistic insert shows at once and stays after the server confirms it`.
3. `an insert that the hook rejects leaves the collection` and the transaction's promise rejects with the code.
4. `a where filter reaches the server`: a live query with `eq(note.private, false)`; assert, through a spy on the connection, that the `sub` message has a `where` tree and not null.
5. `an operator that cannot be translated fails with its name`.

Run: `cd client && pnpm exec vitest run`
Expected: FAIL (modules do not exist).

- [ ] **Step 4: Implement `protocol.ts` and `connection.ts`**

`protocol.ts`: the message types of the spec, section 6, as TypeScript unions; `type Scalar = string | number | boolean | null`; `type Row = Record<string, Scalar>`; `type Expr` as a union of the node forms.

`connection.ts` rules:
- One `WebSocket`. On open: send `hello`; on `ready`: send a `sub` for each active subscription with a new id.
- `subscribe` stores `{ collection, where, handlers }` and sends `sub` if open. It returns a function that sends `unsub` and removes the entry.
- `write` sends `write` with a new id and keeps `{ resolve, reject, seq? }`. On `writeResult` with `ok: false` it rejects. With `ok: true` it stores `seq`. On each `commit` it resolves every stored write whose `seq` is at or below the commit's. A `commit` can come before the `writeResult`; keep the highest `commit` seen and check it when the `writeResult` arrives.
- On close: reject each write that is not settled with `offline`; reconnect after 250 ms, then 500 ms, then 1 s, at most 1 s between tries.
- A `snapshot` after a reconnect replaces the rows: call `onSnapshot`.
- No `any`. Parse each message through a function that checks `t` and returns the typed union.

- [ ] **Step 5: Implement `collection.ts`**

From the answers of Step 1. Required behaviour:
- `syncMode: 'on-demand'`. Each `loadSubset` call translates its `where` to a Ferrobase tree and calls `connection.subscribe`; its promise resolves when the snapshot is in the collection.
- `onSnapshot` writes the difference between the rows that the collection holds for that subscription and the new rows (insert, update, delete), so a snapshot after a reconnect does not flash the list.
- `onInsert`, `onUpdate`, `onDelete` write through the sync API.
- The collection's insert, update and delete handlers map each mutation to a `WriteOp` and `await connection.write(ops)`. An error is thrown again, so TanStack DB reverts.
- `getKey: (row) => row.id`.

Run: `cd client && pnpm exec vitest run`
Expected: PASS, 10 tests. Run `pnpm exec tsc --noEmit`: no errors.

- [ ] **Step 6: Commit**

```bash
git add client
git commit -m "feat(client): connection with settle by sequence number, and a TanStack DB collection"
```

---

### Task 11: Example UI and end-to-end tests

**Files:**
- Create: `example/lib/db.ts`, `e2e/package.json`, `e2e/playwright.config.ts`, `e2e/start-server.sh`, `e2e/notes.spec.ts`
- Modify: `example/package.json` (add `@tanstack/react-db`, `@ferrobase/client`), `example/app/index.tsx`

**Interfaces:**
- Consumes: Tasks 9 and 10.
- Produces: test ids `note-title-input`, `note-private-switch`, `note-add`, `note-error`, `note-row-<id>`, `note-title-<id>`, `note-delete-<id>`, `note-toggle-private-<id>`, `notes-count`.

- [ ] **Step 1: Write the failing e2e tests**

`e2e/start-server.sh`:
```bash
#!/bin/sh
# Starts the release binary on the example app with no JS runtime on PATH, on port 4200.
set -e
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
for tool in node bun deno npm npx pnpm; do
    if env -i PATH="/usr/bin:/bin" /bin/sh -c "command -v $tool" >/dev/null 2>&1; then
        echo "error: $tool is on the clean PATH" >&2
        exit 1
    fi
done
DATA="$(mktemp -d)"
exec env -i HOME="$HOME" PATH="/usr/bin:/bin" "$ROOT/target/release/ferrobase" serve --app "$ROOT/example" --data "$DATA" --port 4200 --insecure-dev-auth
```

`e2e/playwright.config.ts`: `webServer: { command: './start-server.sh', url: 'http://127.0.0.1:4200', reuseExistingServer: false }`, `use: { baseURL: 'http://127.0.0.1:4200' }`, `reporter: 'line'`, one worker (the tests share one server and one database; each test uses its own note titles and asserts on those rows only).

`e2e/notes.spec.ts`:
```ts
import { type Browser, expect, type Page, test } from '@playwright/test'

const open = async (browser: Browser, user: string): Promise<Page> => {
    const context = await browser.newContext()
    const page = await context.newPage()
    const errors: string[] = []
    page.on('pageerror', (error) => errors.push(error.message))
    await page.goto(`/?user=${user}`)
    await expect(page.getByTestId('notes-count')).toBeVisible()
    // a page error fails the test that caused it
    page.on('close', () => expect(errors).toEqual([]))
    return page
}

const add = async (page: Page, title: string, isPrivate = false) => {
    await page.getByTestId('note-title-input').fill(title)
    if (isPrivate) await page.getByTestId('note-private-switch').click()
    await page.getByTestId('note-add').click()
}

const rowWithTitle = (page: Page, title: string) => page.locator('[data-testid^="note-row-"]', { hasText: title })

test('a note that Alice adds appears on Bob\'s page with no reload', async ({ browser }) => {
    const alice = await open(browser, 'alice')
    const bob = await open(browser, 'bob')
    await add(alice, 'Shared note one')
    await expect(rowWithTitle(alice, 'Shared note one')).toBeVisible()
    await expect(rowWithTitle(bob, 'Shared note one')).toBeVisible()
})

test('a private note is hidden from Bob, appears when made public, and leaves when made private again', async ({ browser }) => {
    const alice = await open(browser, 'alice')
    const bob = await open(browser, 'bob')
    await add(alice, 'Secret note two', true)
    await expect(rowWithTitle(alice, 'Secret note two')).toBeVisible()
    // a marker note proves that Bob's page has the later change, so "not visible" is not a race
    await add(alice, 'Marker two')
    await expect(rowWithTitle(bob, 'Marker two')).toBeVisible()
    await expect(rowWithTitle(bob, 'Secret note two')).toHaveCount(0)

    await rowWithTitle(alice, 'Secret note two').locator('[data-testid^="note-toggle-private-"]').click()
    await expect(rowWithTitle(bob, 'Secret note two')).toBeVisible()

    await rowWithTitle(alice, 'Secret note two').locator('[data-testid^="note-toggle-private-"]').click()
    await expect(rowWithTitle(bob, 'Secret note two')).toHaveCount(0)
})

test('a note with a blank title is rejected: the error shows and the row does not stay', async ({ browser }) => {
    const alice = await open(browser, 'alice')
    const before = await alice.getByTestId('notes-count').textContent()
    await add(alice, '   ')
    await expect(alice.getByTestId('note-error')).toHaveText('A note needs a title')
    await expect(alice.getByTestId('notes-count')).toHaveText(before ?? '')
})

test('the hook trims the title', async ({ browser }) => {
    const alice = await open(browser, 'alice')
    const bob = await open(browser, 'bob')
    await add(alice, '   Padded note four   ')
    const row = rowWithTitle(bob, 'Padded note four')
    await expect(row.locator('[data-testid^="note-title-"]')).toHaveText('Padded note four')
})

test('Bob has no delete button on Alice\'s note, and Alice can delete it for both', async ({ browser }) => {
    const alice = await open(browser, 'alice')
    const bob = await open(browser, 'bob')
    await add(alice, 'Note five to delete')
    await expect(rowWithTitle(bob, 'Note five to delete')).toBeVisible()
    await expect(rowWithTitle(bob, 'Note five to delete').locator('[data-testid^="note-delete-"]')).toHaveCount(0)
    await rowWithTitle(alice, 'Note five to delete').locator('[data-testid^="note-delete-"]').click()
    await expect(rowWithTitle(bob, 'Note five to delete')).toHaveCount(0)
})

test('a reload shows the stored notes', async ({ browser }) => {
    const alice = await open(browser, 'alice')
    await add(alice, 'Note six stays')
    await expect(rowWithTitle(alice, 'Note six stays')).toBeVisible()
    await alice.reload()
    await expect(rowWithTitle(alice, 'Note six stays')).toBeVisible()
})
```

Run: `cargo build --release -p ferrobase && cd e2e && pnpm install && pnpm exec playwright install chromium && pnpm exec playwright test`
Expected: FAIL (the screen has only the text `Notes`).

- [ ] **Step 2: Write `example/lib/db.ts`**

```ts
import { connect, ferrobaseCollection } from '@ferrobase/client'
import { createCollection } from '@tanstack/react-db'

export interface Note {
    id: string
    title: string
    private: boolean
    owner: string
}

const params = new URLSearchParams(globalThis.location?.search ?? '')

// The slice has no authentication: the user id comes from the URL.
export const userId = params.get('user') ?? 'anonymous'

const wsUrl = `${globalThis.location.protocol === 'https:' ? 'wss' : 'ws'}://${globalThis.location.host}/ws`

export const connection = connect({ url: wsUrl, userId })

export const notesCollection = createCollection(ferrobaseCollection<Note>({ connection, collection: 'notes' }))
```

- [ ] **Step 3: Write the screen**

`example/app/index.tsx`: one component `NotesScreen` and one hook `useNotes()` above it.

- `useNotes()` returns `{ notes, title, setTitle, isPrivate, setIsPrivate, error, addNote, deleteNote, togglePrivate }`.
  - `notes` comes from `useLiveQuery((query) => query.from({ note: notesCollection }).orderBy(({ note }) => note.title))`.
  - `addNote` calls `notesCollection.insert({ id: crypto.randomUUID(), title, private: isPrivate, owner: userId })`, clears the input, and sets `error` from a rejected transaction (`error.message`), or clears it.
  - `deleteNote(id)` and `togglePrivate(note)` use `notesCollection.delete` and `notesCollection.update`.
- The JSX has: `TextInput` (`testID="note-title-input"`), `Switch` (`note-private-switch`), `Pressable` (`note-add`), `Text` (`note-error`, rendered only when `error` is not empty), `Text` (`notes-count`, the number of notes), and one row component `NoteRow` for each note with `note-row-<id>`, `note-title-<id>`, and, only when `note.owner === userId`, `note-toggle-private-<id>` and `note-delete-<id>`.
- Styles: `StyleSheet.create`, no styling library.
- Keep the JSX free of logic: the row list is built above the `return`.

- [ ] **Step 4: Run all checks**

```bash
cargo test --workspace
cargo build --release -p ferrobase
(cd client && pnpm exec vitest run && pnpm exec tsc --noEmit)
(cd example && pnpm exec tsc --noEmit)
(cd e2e && pnpm exec playwright test)
```
Expected: all pass; 6 e2e tests. Run the e2e tests 5 times in a row; a failure in any run is a bug.

- [ ] **Step 5: Commit**

```bash
git add example e2e
git commit -m "feat(example): notes screen with a live query, and end-to-end tests"
```

---

### Task 12: Full CI, the Hermes compiler on Linux, and the README

**Files:**
- Modify: `.github/workflows/ci.yml`
- Create: `README.md`

- [ ] **Step 1: Extend the `rust` job to run every check**

After `cargo build --release -p ferrobase`, add:
```yaml
            - uses: pnpm/action-setup@v4
              with:
                  version: 12
            - uses: actions/setup-node@v4
              with:
                  node-version: 22
            - run: pnpm install
              working-directory: client
            - run: pnpm install
              working-directory: example
            - run: pnpm install
              working-directory: e2e
            - run: pnpm exec vitest run
              working-directory: client
            - run: pnpm exec playwright install --with-deps chromium
              working-directory: e2e
            - run: pnpm exec playwright test
              working-directory: e2e
            - uses: actions/upload-artifact@v4
              if: failure()
              with:
                  name: playwright-${{ matrix.os }}
                  path: e2e/test-results
```

- [ ] **Step 2: Add the Hermes job**

```yaml
    hermes-linux:
        strategy:
            fail-fast: false
            matrix:
                os: [ubuntu-24.04, ubuntu-24.04-arm]
        runs-on: ${{ matrix.os }}
        steps:
            - run: sudo apt-get update && sudo apt-get install -y cmake ninja-build
            - run: git clone --depth 1 --branch hermes-v260318099.0.4 https://github.com/facebook/hermes
            - run: cmake -S hermes -B build -G Ninja -DCMAKE_BUILD_TYPE=Release
            - run: cmake --build build --target hermesc
            - name: Compile a file and check the bytecode version
              run: |
                  echo 'var x = 1;' > probe.js
                  build/bin/hermesc -emit-binary -out probe.hbc probe.js
                  VERSION=$(od -A n -t u4 -j 8 -N 4 probe.hbc | tr -d ' ')
                  echo "bytecode version: $VERSION"
                  test "$VERSION" = "99"
            - run: ls -l build/bin/hermesc
```

- [ ] **Step 3: Run CI and read each job**

Push the branch. All 5 jobs must pass (3 `rust`, 2 `hermes-linux`). For a failing job, read the log, find the cause, and fix it in the code or the workflow. If the repository still has no remote, stop and tell the human: the slice's main purpose (a Linux build) is not proved until these jobs run.

- [ ] **Step 4: Write the README**

`README.md`: what Ferrobase is (2 sentences, from the overall design's section 1); the state ("thin slice"); the quick start:
```bash
(cd example && pnpm install)
cargo run --release -p ferrobase -- serve --app example --data /tmp/ferrobase-data --port 4200 --insecure-dev-auth
# open http://127.0.0.1:4200/?user=alice and http://127.0.0.1:4200/?user=bob
```
the checks (the 5 commands of Task 11, Step 4); the layout (the tree of the spec, section 4); links to the two specs and to `spike/answers/SUMMARY.md`. State that there is no authentication.

- [ ] **Step 5: Commit**

```bash
git add .github README.md
git commit -m "ci: client and end-to-end tests on three targets, Hermes compiler on Linux; add the README"
```

---

## Order and dependencies

1 → 2 → 3 → 4 → 5 → 6 → 7 → 8 → 9 → 10 → 11 → 12, with these exceptions: Task 5 needs only Task 4's `Hooks` trait; Task 6 needs only Task 4's `Change`; Task 8 needs Task 5 for one test. Tasks 5, 6 and 8 can be done in any order after Task 4.

Stop and report to the human if Task 1 cannot prove a Linux build, or if Task 10, Step 1 finds that TanStack DB cannot do the settle rule.
