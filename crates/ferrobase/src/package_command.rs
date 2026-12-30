//! `ferrobase package list` and `ferrobase package check` (spec 17.1, ruling 20 of plan 4a-1).
use std::{collections::BTreeSet, path::Path};

use anyhow::Context;
use ferrobase_data::{PackageRow, connection, packages::rows_on};
use ferrobase_packages::{manifest::ManifestError, set::SetCheckFailed};
use rusqlite::OpenFlags;
use serde_json::{Value, json};

use crate::{
    app::{Package, PackageLoadFailed, base_set},
    migrate::{Outcome, database_file},
    rust_runtime::PackageState,
};

/// One line of the failures of a check: what a script reads as `{code, package, message}`.
struct Failure {
    code: &'static str,
    package: String,
    message: String,
}

/// `ferrobase package list --data <dir> [--json]`: the rows of `_packages`, with the state of each Rust package (ruling 23).
/// A server that runs on `data` gives the rows and the state that it decided (`stateSource` is `server`); with no server
/// the command opens the database read-only, takes no lock and computes the state from the env, the `.env` file, the
/// configuration file and the stored secrets (`stateSource` is `offline`). It never creates the database.
///
/// # Errors
/// A data directory with no database, a database that cannot be read, and an answer of the server that is not a list.
pub async fn list(data: &Path, json: bool) -> anyhow::Result<Outcome> {
    let packages = match from_server(data).await? {
        Some(packages) => packages,
        None => offline_rows(data)?,
    };
    let stdout = if json { document(&json!({ "packages": packages })) } else { list_text(&packages) };
    Ok(Outcome { code: 0, stdout, stderr: String::new() })
}

/// The rows that the server on `data` answers, or `None` when no server runs or the server has no `package.list` (a
/// server of an older build).
async fn from_server(data: &Path) -> anyhow::Result<Option<Vec<Value>>> {
    let Some(stream) = ferrobase_auth::control::reach_socket(data).map_err(|error| anyhow::anyhow!("{}: {}", error.code, error.message))?
    else {
        return Ok(None);
    };
    let request = json!({"v": ferrobase_auth::control::VERSION, "op": "package.list", "args": {}});
    let answer =
        ferrobase_auth::control::call(stream, &request).await.map_err(|error| anyhow::anyhow!("{}: {}", error.code, error.message))?;
    if answer["ok"] == true {
        let packages = answer["result"]["packages"].as_array().context("the server did not answer a list of packages")?;
        return Ok(Some(packages.clone()));
    }
    if answer["error"]["code"] == "unknown_op" {
        return Ok(None);
    }
    anyhow::bail!("the server refused package.list: {}", answer["error"]["message"].as_str().unwrap_or("no message"))
}

/// The rows of the database of `data`, read with no lock, and the state of each Rust row computed here.
fn offline_rows(data: &Path) -> anyhow::Result<Vec<Value>> {
    let file = database_file(data)?;
    let conn = connection::open_with_flags(&file, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .with_context(|| format!("cannot open {} to read", file.display()))?;
    let rows = rows_on(&conn).with_context(|| format!("cannot read the installed packages of {}", file.display()))?;
    let rust: Vec<&str> = rows.iter().filter(|row| row.kind == "rust").map(|row| row.name.as_str()).collect();
    let states = crate::rust_runtime::offline_states(data, &rust)?;
    rows_json(&rows, &states, "offline")
}

/// One line for each row: `name  kind  origin  version  source`, and for a Rust package its state and the keys that it
/// misses.
fn list_text(packages: &[Value]) -> String {
    if packages.is_empty() {
        return "no packages recorded\n".to_string();
    }
    let mut text = String::new();
    for package in packages {
        let field = |name: &str| package[name].as_str().unwrap_or_default().to_owned();
        let mut line = format!("{}  {}  {}  {}  {}", field("name"), field("kind"), field("origin"), field("version"), package["source"]);
        if let Some(state) = package["state"].as_str() {
            line.push_str(&format!("  {state}"));
            let missing: Vec<&str> = package["missing"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            if !missing.is_empty() {
                line.push_str(&format!("  (no value for {})", missing.join(", ")));
            }
        }
        text.push_str(&ferrobase_build::printable(&line));
        text.push('\n');
    }
    text
}

/// The JSON of each row of `_packages`, with the `state` of a Rust package in `states` (`null` for another row), its
/// `missing` keys, and `stateSource`: `server` or `offline`.
///
/// # Errors
/// A column that is not JSON.
pub fn rows_json(rows: &[PackageRow], states: &[PackageState], source: &str) -> anyhow::Result<Vec<Value>> {
    let mut packages = Vec::with_capacity(rows.len());
    for row in rows {
        let parse = |column: &str, text: &str| {
            ferrobase_json::from_str::<Value>(text).with_context(|| format!("the column {column} of the package {} is not JSON", row.name))
        };
        let state = states.iter().find(|state| state.package == row.name);
        let manifest = parse("manifest", &row.manifest)?;
        packages.push(json!({
            "name": row.name,
            "kind": row.kind,
            "origin": row.origin,
            "version": row.version,
            "source": parse("source", &row.source)?,
            "grants": parse("grants", &row.grants)?,
            "capabilities": manifest["capabilities"],
            "state": state.map(|state| state.state),
            "missing": state.map_or_else(Vec::new, |state| state.missing.clone()),
            "stateSource": source,
        }));
    }
    Ok(packages)
}

/// `ferrobase package check --app <dir> [--json]`: the base set (manifests, set check, order) with no database. Exit 0
/// prints the order; exit 1 prints each failure with its code.
///
/// # Errors
/// An app directory that is not there, and a failure that is not a failure of the set (a file that cannot be read).
pub async fn check(app: &Path, json: bool) -> anyhow::Result<Outcome> {
    let rust = crate::rust_packages::compiled_in()?;
    match base_set(app, &mut BTreeSet::new(), &rust).await {
        Ok(packages) => {
            let order: Vec<&str> = packages.iter().map(|package| package.name.as_str()).collect();
            let kinds: Vec<Value> = packages
                .iter()
                .map(|package| json!({ "name": package.name.as_str(), "kind": manifest_kind(package), "source": source_of(package) }))
                .collect();
            let stdout = if json {
                document(&json!({ "status": "ok", "order": order, "packages": kinds }))
            } else if order.is_empty() {
                "order: (no packages)\n".to_string()
            } else {
                let mut text = format!("order: {}\n", order.join(", "));
                for package in &packages {
                    text.push_str(&format!("{}  {}  {}\n", package.name, manifest_kind(package), source_of(package)));
                }
                text
            };
            Ok(Outcome { code: 0, stdout, stderr: String::new() })
        }
        Err(error) => {
            let Some(failures) = failures_of(&error) else { return Err(error) };
            Ok(failed(&failures, json))
        }
    }
}

/// `js` or `rust`.
fn manifest_kind(package: &Package) -> &'static str {
    if package.rust().is_some() { "rust" } else { "js" }
}

/// Where the code of the package comes from, as `_packages.source` has it.
fn source_of(package: &Package) -> Value {
    package.source_json()
}

/// The failures that the typed errors of `base_set` hold, in their order; `None` for any other error.
fn failures_of(error: &anyhow::Error) -> Option<Vec<Failure>> {
    if let Some(set) = error.downcast_ref::<SetCheckFailed>() {
        return Some(
            set.0
                .iter()
                .map(|failure| Failure { code: failure.code, package: failure.package.clone(), message: failure.message.clone() })
                .collect(),
        );
    }
    if let Some(load) = error.downcast_ref::<PackageLoadFailed>() {
        return Some(load.0.iter().map(manifest_failure).collect());
    }
    error.downcast_ref::<ManifestError>().map(|manifest| vec![manifest_failure(manifest)])
}

fn manifest_failure(error: &ManifestError) -> Failure {
    let place = if error.field.is_empty() { error.file.clone() } else { format!("{}, field \"{}\"", error.file, error.field) };
    Failure { code: error.code, package: error.package.clone(), message: format!("{place}: {}", error.message) }
}

fn failed(failures: &[Failure], json: bool) -> Outcome {
    if json {
        let failures: Vec<Value> = failures.iter().map(|f| json!({ "code": f.code, "package": f.package, "message": f.message })).collect();
        return Outcome { code: 1, stdout: document(&json!({ "status": "error", "failures": failures })), stderr: String::new() };
    }
    let mut stderr = String::new();
    for failure in failures {
        let line = format!("{} ({}): {}", failure.code, failure.package, failure.message);
        stderr.push_str(&ferrobase_build::printable(&line));
        stderr.push('\n');
    }
    Outcome { code: 1, stdout: String::new(), stderr }
}

fn document(value: &Value) -> String {
    format!("{value}\n")
}

/// The text of one control request.
fn control_request(op: &str, args: Value) -> Value {
    json!({"v": ferrobase_auth::control::VERSION, "op": op, "args": args})
}

/// One request to the server on `data`: its result, or the error `code: message`. `unknown_op` (a `dev` session, which runs
/// no operation) is `operations_need_serve` (ruling 27).
async fn call_server(stream: std::os::unix::net::UnixStream, request: &Value) -> anyhow::Result<Value> {
    match server_answer(stream, request).await? {
        Ok(result) => Ok(result),
        Err(refused) => anyhow::bail!("{}: {}", refused.code, refused.message),
    }
}

/// One request to the server on `data`: its result, or the refusal of the server (its code and its text; a result
/// `{refused: {code, message, details}}` is a refusal of a plan too). `unknown_op` is `operations_need_serve`.
///
/// # Errors
/// The socket fails.
async fn server_answer(
    stream: std::os::unix::net::UnixStream,
    request: &Value,
) -> anyhow::Result<Result<Value, crate::operation::OpRefused>> {
    use crate::operation::OpRefused;
    let answer =
        ferrobase_auth::control::call(stream, request).await.map_err(|error| anyhow::anyhow!("{}: {}", error.code, error.message))?;
    if answer["ok"] == true {
        let result = answer["result"].clone();
        if let Some(refused) = result.get("refused").filter(|refused| refused.is_object()) {
            let text = |key: &str| refused[key].as_str().unwrap_or_default().to_string();
            let details =
                refused["details"].as_array().into_iter().flatten().filter_map(|detail| detail.as_str().map(String::from)).collect();
            return Ok(Err(OpRefused { code: text("code"), message: text("message"), details }));
        }
        return Ok(Ok(result));
    }
    let code = answer["error"]["code"].as_str().unwrap_or("operation_failed");
    let message = answer["error"]["message"].as_str().unwrap_or("no message");
    if code == "unknown_op" {
        return Ok(Err(OpRefused::new(
            "operations_need_serve",
            "the server on this data directory runs no package operation (a `ferrobase dev` session); stop it, or run the operation on `ferrobase serve`",
        )));
    }
    Ok(Err(OpRefused::new(code, message)))
}

/// The end of a command that a refusal stopped: exit 1 and the refusal as the JSON `{status, code, message, details}` or as
/// one line on stderr.
fn refusal_outcome(refusal: &crate::operation::OpRefused, json: bool) -> Outcome {
    if json {
        let value = json!({"status": "error", "code": refusal.code, "message": refusal.message, "details": refusal.details});
        return Outcome { code: 1, stdout: document(&value), stderr: String::new() };
    }
    Outcome { code: 1, stdout: String::new(), stderr: format!("error: {}\n", ferrobase_build::printable(&refusal.to_string())) }
}

/// What the operator asked, as the command line gave it.
pub struct OperateArgs {
    /// `--app`.
    pub app: std::path::PathBuf,
    /// `--data`.
    pub data: std::path::PathBuf,
    /// The kind of the operation.
    pub kind: crate::operation::OpKind,
    /// The packages, as the operator wrote them.
    pub specs: Vec<String>,
    /// `--dry-run`.
    pub dry_run: bool,
    /// `--allow-data-loss`.
    pub allow_data_loss: bool,
    /// `--files-gone`.
    pub files_gone: bool,
    /// `--skip-memory-check`.
    pub skip_memory_check: bool,
    /// `--keep-prebuilt-native`.
    pub keep_prebuilt_native: bool,
    /// `--new-store-binary`.
    pub new_store_binary: bool,
    /// Each `--grant <package>:<capability>`, as the operator wrote it.
    pub grants: Vec<String>,
    /// `--grant-all`.
    pub grant_all: bool,
    /// `--json`.
    pub json: bool,
    /// `--no-wait`.
    pub no_wait: bool,
}

/// `ferrobase package install|upgrade|downgrade|uninstall` (spec 17.1, ruling 25): through the server that holds the data
/// directory (the control op, then `package.ops` with `wait` unless `--no-wait`), or with no server the steps here, under
/// the lock of the directory. Exit 0 for a plan or an operation that is `done`; exit 1 for a refusal or an operation that
/// did not end `done`.
///
/// # Errors
/// A spec that does not read, a server that does not answer, or a record that cannot be written.
pub async fn operate(args: OperateArgs) -> anyhow::Result<Outcome> {
    use crate::operation::{Actor, OpRefused, OpRequest, Spec};
    let refused = refusal_outcome;
    // The grants are read first (ruling 11 of plan 4f); a server reads the texts again.
    let grants = match crate::operation::request::parse_grants(&args.grants) {
        Ok(grants) => grants,
        Err(refusal) => return Ok(refused(&refusal, args.json)),
    };
    let mut specs = Vec::with_capacity(args.specs.len());
    for text in &args.specs {
        match Spec::parse(args.kind, text) {
            Ok(spec) => specs.push(spec),
            Err(text) => return Ok(refused(&OpRefused::of_text(&text, "invalid_spec"), args.json)),
        }
    }
    let kind = args.kind.as_str();
    let outcome = match ferrobase_auth::control::reach(&args.data) {
        Ok(ferrobase_auth::control::Reach::Socket(stream)) => {
            let request = control_request(
                &format!("package.{kind}"),
                json!({
                    "specs": args.specs,
                    "dryRun": args.dry_run,
                    "allowDataLoss": args.allow_data_loss,
                    "filesGone": args.files_gone,
                    "skipMemoryCheck": args.skip_memory_check,
                    "keepPrebuiltNative": args.keep_prebuilt_native,
                    "newStoreBinary": args.new_store_binary,
                    "grants": args.grants,
                    "grantAll": args.grant_all,
                }),
            );
            let started = match server_answer(stream, &request).await? {
                Ok(started) => started,
                Err(refusal) => return Ok(refused(&refusal, args.json)),
            };
            let id = started["operation"].as_str().map(str::to_string);
            match id {
                Some(id) if !args.no_wait => {
                    let stream = ferrobase_auth::control::reach_socket(&args.data)
                        .map_err(|error| anyhow::anyhow!("{}: {}", error.code, error.message))?
                        .context("the server stopped while the operation ran")?;
                    let row = call_server(stream, &control_request("package.ops", json!({"id": id, "wait": true}))).await?;
                    crate::operation::OpOutcome {
                        operation: Some(id),
                        plan: row["plan"].clone(),
                        state: row["state"].as_str().unwrap_or_default().to_string(),
                        error: row.get("error").cloned().filter(|error| !error.is_null()),
                    }
                }
                _ => crate::operation::OpOutcome {
                    operation: id,
                    plan: started["plan"].clone(),
                    state: started["state"].as_str().unwrap_or("planned").to_string(),
                    error: None,
                },
            }
        }
        Ok(ferrobase_auth::control::Reach::Direct(plain)) => {
            // The lock of every other command: the plain lock goes first, as a second lock of the same file from this
            // process would not be granted.
            drop(plain);
            let request = OpRequest {
                kind: args.kind,
                specs,
                dry_run: args.dry_run,
                allow_data_loss: args.allow_data_loss,
                files_gone: args.files_gone,
                skip_memory_check: args.skip_memory_check,
                keep_prebuilt_native: args.keep_prebuilt_native,
                new_store_binary: args.new_store_binary,
                grants,
                grant_all: args.grant_all,
                keep_range: false,
                expect_from: std::collections::BTreeMap::new(),
                actor: Actor::Cli,
            };
            match crate::operation::run_direct(&args.app, &args.data, request).await {
                Ok(outcome) => outcome,
                Err(error) => match error.downcast_ref::<OpRefused>() {
                    Some(refusal) => return Ok(refused(refusal, args.json)),
                    None => return Err(error),
                },
            }
        }
        Ok(ferrobase_auth::control::Reach::Unreachable { cause }) => {
            let cause = cause.map_or_default(|text| format!(": {text}"));
            anyhow::bail!("server_unreachable: a server holds the data directory and its control socket does not answer{cause}")
        }
        Err(error) => anyhow::bail!("{}: {}", error.code, error.message),
    };
    let good = matches!(outcome.state.as_str(), "done" | "planned");
    let code = if good { 0 } else { 1 };
    if args.json {
        return Ok(Outcome { code, stdout: document(&serde_json::to_value(&outcome)?), stderr: String::new() });
    }
    let id = outcome.operation.as_deref().unwrap_or("(dry run)");
    let stdout = if outcome.operation.is_none() {
        format!("{}\n", serde_json::to_string_pretty(&outcome.plan)?)
    } else {
        format!("operation {id} {}\n", outcome.state)
    };
    let stderr = match &outcome.error {
        Some(error) => format!(
            "error: {} (step {}): {}\n",
            error["code"].as_str().unwrap_or_default(),
            error["step"].as_str().unwrap_or_default(),
            ferrobase_build::printable(error["message"].as_str().unwrap_or_default())
        ),
        None => String::new(),
    };
    Ok(Outcome { code, stdout, stderr })
}

/// The answer of the server on `data` to `package.grants`: its JSON, the refusal of the server, or `None` when no server
/// runs or the server has no such op.
async fn grants_from_server(data: &Path, name: &str) -> anyhow::Result<Option<Result<Value, crate::operation::OpRefused>>> {
    let Some(stream) = ferrobase_auth::control::reach_socket(data).map_err(|error| anyhow::anyhow!("{}: {}", error.code, error.message))?
    else {
        return Ok(None);
    };
    let answer = ferrobase_auth::control::call(stream, &control_request("package.grants", json!({ "name": name })))
        .await
        .map_err(|error| anyhow::anyhow!("{}: {}", error.code, error.message))?;
    if answer["ok"] == true {
        return Ok(Some(Ok(answer["result"].clone())));
    }
    let code = answer["error"]["code"].as_str().unwrap_or("operation_failed");
    if code == "unknown_op" {
        return Ok(None);
    }
    let message = answer["error"]["message"].as_str().unwrap_or("no message");
    Ok(Some(Err(crate::operation::OpRefused::new(code, message))))
}

/// The grants of `name` from the database of `data`, read-only (no server runs).
fn grants_offline(data: &Path, name: &str) -> anyhow::Result<Result<Value, crate::operation::OpRefused>> {
    let file = database_file(data)?;
    let conn = connection::open_with_flags(&file, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .with_context(|| format!("cannot open {} to read", file.display()))?;
    let rows = rows_on(&conn).with_context(|| format!("cannot read the installed packages of {}", file.display()))?;
    match rows.iter().find(|row| row.name == name) {
        Some(row) => Ok(Ok(crate::grants_command::show(row)?)),
        None => Ok(Err(crate::grants_command::not_installed(name))),
    }
}

/// One line for each capability: what the package asks and what it has.
fn grants_text(shown: &Value) -> String {
    let field = |name: &str| shown[name].as_str().unwrap_or_default().to_owned();
    let mut lines = vec![format!("{}  {}  {}  granted by {}", field("package"), field("kind"), field("origin"), field("grantedBy"))];
    for capability in ferrobase_data::grants::Capability::ALL {
        let name = capability.name();
        lines.push(format!("  {name}  asked {}  granted {}", shown["capabilities"][name], shown["grants"][name]));
    }
    // Each line is made printable on its own: `printable` escapes a line break, which would make the listing one line.
    lines.iter().map(|line| format!("{}\n", ferrobase_build::printable(line))).collect()
}

/// `ferrobase package grants <name> --data <dir> [--json]` (ruling 13): what the package asks, what it has, and who gives
/// it. A server that runs on `data` answers; with no server (and beside a `dev` session) the command reads the database
/// read-only, as `package list` does (ruling 40).
///
/// # Errors
/// A data directory with no database, and an answer of the server that is not a refusal or a grant document.
pub async fn grants(data: &Path, name: &str, json: bool) -> anyhow::Result<Outcome> {
    let answer = match grants_from_server(data, name).await? {
        Some(answer) => answer,
        None => grants_offline(data, name)?,
    };
    let shown = match answer {
        Ok(shown) => shown,
        Err(refusal) => return Ok(refusal_outcome(&refusal, json)),
    };
    let stdout = if json { document(&shown) } else { grants_text(&shown) };
    Ok(Outcome { code: 0, stdout, stderr: String::new() })
}

/// `ferrobase package revoke|grant <name>:<capability> --data <dir> [--json]` (rulings 13 and 19): through the server that
/// holds the data directory (one swap of the pool generation), or with no server under the lock of the directory (the
/// next start applies it). A `dev` session has no such op: `operations_need_serve`.
///
/// # Errors
/// A server that does not answer, or a database that cannot be written.
pub async fn change(data: &Path, grant: &str, kind: crate::grants_command::GrantChange, json: bool) -> anyhow::Result<Outcome> {
    let (verb, done_text) = match kind {
        crate::grants_command::GrantChange::Revoke => ("revoke", "revoked"),
        crate::grants_command::GrantChange::Grant => ("grant", "granted"),
    };
    let spec = match crate::operation::request::parse_grants(&[grant.to_string()]) {
        Ok(mut specs) => specs.pop().context("plan_internal_error: one grant text gave no grant")?,
        Err(refusal) => return Ok(refusal_outcome(&refusal, json)),
    };
    let done = match ferrobase_auth::control::reach(data) {
        Ok(ferrobase_auth::control::Reach::Socket(stream)) => {
            match server_answer(stream, &control_request(&format!("package.{verb}"), json!({ "grant": grant }))).await? {
                Ok(done) => done,
                Err(refusal) => return Ok(refusal_outcome(&refusal, json)),
            }
        }
        Ok(ferrobase_auth::control::Reach::Direct(plain)) => {
            // The lock of every other command: the plain lock goes first, as a second lock of the same file from this
            // process would not be granted.
            drop(plain);
            let changed = crate::seed_run::off_the_workers(|| crate::grants_command::change_offline(data, &spec, kind));
            match changed {
                Ok(done) => done,
                Err(error) => match error.downcast_ref::<crate::operation::OpRefused>() {
                    Some(refusal) => return Ok(refusal_outcome(refusal, json)),
                    None => return Err(error),
                },
            }
        }
        Ok(ferrobase_auth::control::Reach::Unreachable { cause }) => {
            let cause = cause.map_or_default(|text| format!(": {text}"));
            anyhow::bail!("server_unreachable: a server holds the data directory and its control socket does not answer{cause}")
        }
        Err(error) => anyhow::bail!("{}: {}", error.code, error.message),
    };
    let stdout = if json { document(&done) } else { format!("{}:{} {done_text}\n", spec.package, spec.capability.name()) };
    Ok(Outcome { code: 0, stdout, stderr: String::new() })
}

/// `ferrobase package fetch --data <dir> --app <dir> [--json]` (ruling 19 of plan 4g): the refill of the store that a start
/// runs, with no server, under the lock of the data directory: each tarball that `_package_lock` names and the store lacks
/// is fetched (its integrity checked), and the module tree and the links of the npm packages are made again. A server that
/// holds the directory is `server_running`. Exit 0 with `{fetched, warnings}`; exit 1 for a refusal.
///
/// # Errors
/// A server that does not answer, a data directory that cannot be locked, a setting that does not read.
pub async fn fetch(data: &Path, app: &Path, json: bool) -> anyhow::Result<Outcome> {
    use crate::operation::OpRefused;
    match ferrobase_auth::control::reach(data) {
        // The lock of every other command: the plain lock goes first, as a second lock of the same file from this process
        // would not be granted.
        Ok(ferrobase_auth::control::Reach::Direct(plain)) => drop(plain),
        Ok(ferrobase_auth::control::Reach::Socket(_)) => {
            let refusal = OpRefused::new(
                "server_running",
                "a server runs on this data directory: its start fills the store; stop it to fetch with no server",
            );
            return Ok(refusal_outcome(&refusal, json));
        }
        Ok(ferrobase_auth::control::Reach::Unreachable { cause }) => {
            let cause = cause.map_or_default(|text| format!(": {text}"));
            anyhow::bail!("server_unreachable: a server holds the data directory and its control socket does not answer{cause}")
        }
        Err(error) => anyhow::bail!("{}: {}", error.code, error.message),
    }
    // Held to the end: no server and no other command runs on the directory while the store and the tree change.
    let lock = crate::seed_run::off_the_workers(|| {
        crate::check_data_dir(data, false)?;
        crate::lock_data_dir(data)
    })?;
    let dir = crate::seed_run::off_the_workers(|| crate::operation::steps::dir_settings(app, data))?;
    let refilled = crate::npm_source::refill_store(data, app, || crate::operation::steps::npm_settings(data, &dir)).await;
    drop(lock);
    let report = match refilled {
        Ok(report) => report,
        // Each error of the refill has its code (`package_store_missing`, `npm_pin_missing`, `storage`, ...).
        Err(error) => return Ok(refusal_outcome(&OpRefused::of_text(&format!("{error:#}"), "plan_internal_error"), json)),
    };
    if json {
        return Ok(Outcome { code: 0, stdout: document(&serde_json::to_value(&report)?), stderr: String::new() });
    }
    let mut stdout = String::new();
    for entry in &report.fetched {
        stdout.push_str(&format!("fetched {}\n", ferrobase_build::printable(entry)));
    }
    stdout.push_str(&format!("{} entries fetched\n", report.fetched.len()));
    let stderr: String = report.warnings.iter().map(|warning| format!("warning: {}\n", ferrobase_build::printable(warning))).collect();
    Ok(Outcome { code: 0, stdout, stderr })
}

/// `ferrobase package ops [id] --data <dir> [--json]`: the record of the operations, through the server or read-only
/// with no server. With an id: that row with its plan; else the newest rows, newest first.
///
/// # Errors
/// A data directory with no database, an unknown id, or an answer of the server that is not a row.
pub async fn ops(data: &Path, id: Option<&str>, json: bool) -> anyhow::Result<Outcome> {
    let limit = crate::operation::steps::OPS_LIST_LIMIT;
    let rows: Vec<Value> =
        match ferrobase_auth::control::reach_socket(data).map_err(|error| anyhow::anyhow!("{}: {}", error.code, error.message))? {
            Some(stream) => {
                let answer = call_server(stream, &control_request("package.ops", json!({"id": id}))).await?;
                match id {
                    Some(_) => vec![answer],
                    None => answer["ops"].as_array().cloned().context("the server did not answer a list of operations")?,
                }
            }
            None => {
                let rows = crate::operation::record::ops_offline(data, id, limit)?;
                rows.iter().map(serde_json::to_value).collect::<Result<_, _>>()?
            }
        };
    if let Some(id) = id
        && rows.is_empty()
    {
        anyhow::bail!("operation_unknown: no operation has the id {id}");
    }
    if json {
        let value = match id {
            Some(_) => rows.first().cloned().unwrap_or(Value::Null),
            None => json!({ "ops": rows }),
        };
        return Ok(Outcome { code: 0, stdout: document(&value), stderr: String::new() });
    }
    if rows.is_empty() {
        return Ok(Outcome { code: 0, stdout: "no operations recorded\n".to_string(), stderr: String::new() });
    }
    let mut text = String::new();
    for row in &rows {
        let field = |name: &str| row[name].as_str().unwrap_or_default().to_owned();
        let line = format!("{}  {}  {}  {}  {}", field("id"), field("kind"), field("state"), field("actor"), field("step"));
        text.push_str(&ferrobase_build::printable(&line));
        text.push('\n');
    }
    Ok(Outcome { code: 0, stdout: text, stderr: String::new() })
}
