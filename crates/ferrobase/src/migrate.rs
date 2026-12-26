//! The commands that write, check, list and reverse migrations, and print schemas (spec section 8):
//! `migrate generate`, `migrate check`, `migrate status`, `migrate down` and `schema print`.
//!
//! Each command returns an [`Outcome`]: the exit code, the text for stdout (the result only: plain text,
//! or one JSON document with `--json`) and the text for stderr. An error is an `Err`; the binary prints
//! it on stderr, and with `--json` also `{"status":"error","message":...}` on stdout, and exits with 1.
//!
//! Exit codes: 0 success, 1 failure, [`NEEDS_DECISION`] (3) for a change that needs a decision flag.
//! Code 2 stays clap's code for a usage error, so that an agent can tell a typo from a needed decision.
//!
//! `generate` and `check` touch no data directory. The current shape of a package comes from its
//! migration files: core's embedded migrations, the files of each required peer of the package (the closure, in the
//! dependency order of the app) and the package's files run through the real runner
//! (`up`) into a new in-memory database. The package's part of that shape is what its own
//! migrations made (the tables that are new after its files, never a core table or a table of a peer: the runner
//! refuses a package file that changes one), and the tables of its collections. So a package whose `schema.ts` declares
//! no collection still owns the tables that its migrations made, and its last collection can be dropped.
//!
//! Each command loads the base set of the app one time. `status` and `down` of one package are the commands that a
//! developer needs when the set fails its check, so they do not refuse a failing set: `status` shows the errors, and
//! `down` loads only the manifest of its package.
use std::{
    collections::BTreeSet,
    fmt::Write as _,
    path::{Path, PathBuf},
};

use anyhow::{Context, bail};
use ferrobase_data::{APP_PACKAGE, BUILTIN_PACKAGE, PackageName, Schema, connection, table_owner};
use ferrobase_js::PoolDataSteps;
use ferrobase_migrate::{
    Decisions, Down, GenerateError, Migration, MigrationFile, Needed, PackageMigrations, Shape, SkipDataSteps, compare, down_in,
    generate_app_users, generate_part, read_shape, render, up_with, wanted_shape,
};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};

use crate::{
    app::{Package, base_set},
    core_package,
    server_code_settings::ServerCodeSettings,
};

/// The exit code of `migrate generate` when a change needs a decision flag.
pub const NEEDS_DECISION: u8 = 3;

/// What a command prints, and its exit code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// The exit code.
    pub code: u8,
    /// The text for stdout.
    pub stdout: String,
    /// The text for stderr.
    pub stderr: String,
}

impl Outcome {
    fn success(stdout: String) -> Outcome {
        Outcome { code: 0, stdout, stderr: String::new() }
    }
}

/// The text of one JSON document on its own line.
fn document(value: &Value) -> String {
    format!("{value}\n")
}

/// The decision flags of `migrate generate`, each as its values in the order given.
#[derive(Debug, Clone, Default)]
pub struct DecisionFlags {
    /// `--rename old:new`.
    pub rename: Vec<String>,
    /// `--allow-drop path`.
    pub allow_drop: Vec<String>,
    /// `--backfill collection.field=value`.
    pub backfill: Vec<String>,
    /// `--allow-cast collection.field`.
    pub allow_cast: Vec<String>,
    /// `--allow-lossy collection.field`.
    pub allow_lossy: Vec<String>,
}

impl DecisionFlags {
    /// Each flag and its value, in a fixed order.
    fn pairs(&self) -> Vec<(&'static str, &str)> {
        let groups: [(&'static str, &Vec<String>); 5] = [
            ("--rename", &self.rename),
            ("--allow-drop", &self.allow_drop),
            ("--backfill", &self.backfill),
            ("--allow-cast", &self.allow_cast),
            ("--allow-lossy", &self.allow_lossy),
        ];
        groups.into_iter().flat_map(|(flag, values)| values.iter().map(move |value| (flag, value.as_str()))).collect()
    }

    fn decisions(&self) -> anyhow::Result<Decisions> {
        let mut decisions = Decisions::default();
        for (flag, value) in self.pairs() {
            decisions.add(flag, value)?;
        }
        Ok(decisions)
    }
}

/// The arguments of `migrate generate`.
#[derive(Debug, Clone)]
pub struct GenerateArgs {
    /// The app directory, as given.
    pub app: PathBuf,
    /// The package.
    pub package: String,
    /// The name of the migration: `[a-z0-9_]+`.
    pub name: String,
    /// The decisions.
    pub flags: DecisionFlags,
    /// Print one JSON document.
    pub json: bool,
    /// Print the file instead of writing it.
    pub dry_run: bool,
}

/// The package of the app with this name. Core is refused: its migrations are embedded in the binary.
fn find_package<'a>(packages: &'a [Package], app: &Path, name: &str) -> anyhow::Result<&'a Package> {
    refuse_core(name)?;
    packages.iter().find(|package| package.name.as_str() == name).ok_or_else(|| no_such_package(app, name))
}

/// The commands that change migrations (`generate`, `down`) refuse a Rust package: its migrations run from the binary.
/// `check` only reads them, so it does not call this.
fn refuse_rust(name: &str, rust: &ferrobase_packages::rust_package::RustPackages) -> anyhow::Result<()> {
    if rust.find(name).is_some() {
        bail!("the migrations of the Rust package {name} are embedded in the ferrobase binary and cannot be changed with this command");
    }
    Ok(())
}

fn refuse_core(name: &str) -> anyhow::Result<()> {
    if name == BUILTIN_PACKAGE {
        bail!(
            "the migrations of the built-in package {BUILTIN_PACKAGE} are embedded in the ferrobase binary and cannot be changed with this command; name a package of the app"
        );
    }
    Ok(())
}

fn no_such_package(app: &Path, name: &str) -> anyhow::Error {
    anyhow::anyhow!("the app {} has no package \"{name}\": there is no directory packages/{name}", app.display())
}

/// The package of the app with this name, from its own manifest alone: the other packages and the set check are not
/// read, so that the way back from a failing package (`migrate down`) is never blocked by another one.
async fn find_one_package(app: &Path, name: &str) -> anyhow::Result<Package> {
    refuse_core(name)?;
    let dir = app.join("packages").join(name);
    let parsed = PackageName::parse(name).ok().filter(|_| dir.is_dir());
    let Some(package) = parsed else {
        return Err(no_such_package(app, name));
    };
    let manifest = crate::manifest::load_manifest(app, name, &mut BTreeSet::new()).await?;
    let grants = ferrobase_packages::grants::asked_of(&manifest);
    Ok(Package { name: package, source: crate::app::PackageSource::Local { dir }, manifest, origin: crate::app::Origin::App, grants })
}

/// The migrations of a package: its directory, or for a Rust package the files of its decl.
fn migrations_of(package: &Package) -> anyhow::Result<PackageMigrations> {
    crate::backend::package_migrations(package)
}

/// The migrations of the app itself (`<app>/migrations`), then of every package of the app, in dependency order.
/// `generate` and `check` run all of them, as `serve` does, so that a relation to a table of a peer finds the table, and
/// a file that changes a table of another package of the app is refused here as it is at the start.
fn all_migrations(app: &Path, packages: &[Package]) -> anyhow::Result<Vec<PackageMigrations>> {
    std::iter::once(crate::app_users::app_migrations(app)).chain(packages.iter().map(migrations_of)).collect()
}

/// The database that core's migrations and the migration files of every package of the app make, in memory.
struct Current {
    conn: Connection,
    /// The shape after core's migrations alone.
    core: Shape,
    /// The packages of the app: a table that another one of them owns is not in the part of the package.
    owners: BTreeSet<PackageName>,
}

impl Current {
    /// Runs core's migrations, reads the shape, then runs the files of every package. The runner checks the
    /// files first: names, numbers with no gap or duplicate, and that each parses.
    fn build(owners: BTreeSet<PackageName>, packages: &[PackageMigrations]) -> anyhow::Result<Current> {
        let mut conn = connection::open_in_memory().context("cannot open an in-memory database")?;
        let core = core_package::migrations();
        // The shape is what the SQL makes: a data step writes rows, not tables, so it is not run here.
        up_with(&mut conn, std::slice::from_ref(&core), &mut SkipDataSteps)?;
        let core_shape = read_shape(&conn).context("cannot read the tables of the core migrations")?;
        let mut current = Current { conn, core: core_shape, owners };
        current.apply(packages)?;
        Ok(current)
    }

    /// Runs the files of the packages that are not applied yet: core, then the app, then the packages in the order given.
    fn apply(&mut self, packages: &[PackageMigrations]) -> anyhow::Result<()> {
        let mut all = vec![core_package::migrations()];
        all.extend_from_slice(packages);
        up_with(&mut self.conn, &all, &mut SkipDataSteps)?;
        Ok(())
    }

    /// The package's part of the current shape: the tables and objects that are new after the
    /// package's migrations, and the tables of the package's collections. A core table is never in
    /// it: the runner refuses a package file that changes one. A table of a peer is not in it either.
    fn part(&self, schema: &Schema, package: &PackageName) -> anyhow::Result<Shape> {
        let now = read_shape(&self.conn).context("cannot read the tables that the migrations make")?;
        let declared: BTreeSet<String> =
            schema.collections.keys().filter(|name| name.package() == Some(package)).map(ferrobase_data::CollectionName::table).collect();
        let is_core = |table: &String| self.core.tables.contains_key(table);
        let is_peer = |table: &String| table_owner(table, &self.owners).is_some_and(|owner| owner != package);
        let tables = now.tables.into_iter().filter(|(name, _)| declared.contains(name) || !(is_core(name) || is_peer(name))).collect();
        let objects = now
            .objects
            .into_iter()
            .filter(|object| !self.core.objects.contains(object) && !is_core(&object.table) && !is_peer(&object.table))
            .collect();
        Ok(Shape { tables, objects })
    }

    /// The part of `owner` of the current shape and of the shape that `schema` wants: for the app the table `users`,
    /// else the package's part.
    fn parts(&self, schema: &Schema, owner: &PackageName) -> anyhow::Result<(Shape, Shape)> {
        if owner.is_app() {
            let now = read_shape(&self.conn).context("cannot read the tables that the migrations make")?;
            let wanted = wanted_shape(schema).context("cannot make the tables that the schema wants")?;
            return Ok((now.users_table(), wanted.users_table()));
        }
        Ok((self.part(schema, owner)?, wanted_part(schema, owner)?))
    }
}

/// The names of the packages of the app.
fn owners(packages: &[Package]) -> BTreeSet<PackageName> {
    packages.iter().map(|package| package.name.clone()).collect()
}

/// The tables that the schema wants for the package.
fn wanted_part(schema: &Schema, package: &PackageName) -> anyhow::Result<Shape> {
    Ok(wanted_shape(schema).context("cannot make the tables that the schema wants")?.for_package(schema, package))
}

/// True for a name of `[a-z0-9_]+`.
fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// The text for a shell: as it is when it holds only safe characters, else in single quotes.
fn shell_word(text: &str) -> String {
    let safe = !text.is_empty() && text.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-./:=@%+,".contains(&b));
    if safe { text.to_string() } else { format!("'{}'", text.replace('\'', r"'\''")) }
}

/// A flag text (`--backfill notes.state=draft`) as shell words.
fn shell_flag(flag: &str) -> String {
    match flag.split_once(' ') {
        Some((name, value)) => format!("{name} {}", shell_word(value)),
        None => shell_word(flag),
    }
}

/// The `generate` command for a package, as a developer runs it.
fn generate_command(app: &Path, package: &str, name: &str) -> String {
    format!("ferrobase migrate generate --app {} --package {} --name {name}", shell_word(&app.display().to_string()), shell_word(package))
}

/// Writes the next migration of a package (see the module documentation).
///
/// # Errors
///
/// A name that is not `[a-z0-9_]+`, a decision flag of the wrong form, the core package or a package
/// that is not there, a schema that does not load, migration files that the runner refuses, a decision
/// that matches nothing or conflicts with another, a migration that does not give the wanted tables
/// (a defect of the generator), and a file that cannot be written.
pub async fn generate(args: &GenerateArgs) -> anyhow::Result<Outcome> {
    if !valid_name(&args.name) {
        bail!("--name must be one or more of a-z, 0-9 and _ ([a-z0-9_]+); {:?} is not", args.name);
    }
    let decisions = args.flags.decisions()?;
    let rust = crate::rust_packages::compiled_in()?;
    refuse_core(&args.package)?;
    // `--package app` is the app's own migrations: the extra fields of `users` that `users.ts` declares.
    let app_owned = args.package == APP_PACKAGE;
    if !app_owned {
        refuse_rust(&args.package, &rust)?;
    }
    let packages = base_set(&args.app, &mut BTreeSet::new(), &rust).await?;
    let (owner, migrations, dir, relative_dir) = if app_owned {
        (PackageName::app(), crate::app_users::app_migrations(&args.app)?, Some(args.app.as_path()), "migrations".to_string())
    } else {
        let package = find_package(&packages, &args.app, &args.package)?;
        (package.name.clone(), migrations_of(package)?, package.local_dir(), format!("packages/{}/migrations", package.name))
    };
    let schema = crate::schema::compiled_schemas(&args.app, &packages, &crate::core_package::ManagerRoles::NONE).await?.0;
    let all = all_migrations(&args.app, &packages)?;
    let mut current = Current::build(owners(&packages), &all)?;
    let generated = if app_owned {
        let now = read_shape(&current.conn).context("cannot read the tables that the migrations make")?;
        generate_app_users(&now, &schema, &decisions)
    } else {
        generate_part(&current.part(&schema, &owner)?, &schema, &owner, &decisions)
    };
    let migration = match generated {
        Ok(None) => {
            let stdout = if args.json { document(&json!({"status": "no_changes"})) } else { "no changes\n".to_string() };
            return Ok(Outcome::success(stdout));
        }
        Ok(Some(migration)) => migration,
        Err(GenerateError::NeedsDecision(needed)) => return Ok(needs_decision(args, &needed)),
        Err(error) => return Err(error.into()),
    };
    let text = render(&migration);
    let number = migrations.files.len() + 1;
    if number > 9999 {
        bail!("package {owner}: a package has at most 9999 migrations");
    }
    let file_name = format!("{number:04}_{}.sql", args.name);
    let path = format!("{relative_dir}/{file_name}");

    // The new file must give the tables that the schema wants, through the real runner, before it is
    // written: a defect of the generator must never leave a file that makes `serve` refuse to start.
    let mut with_new = migrations.clone();
    with_new.files.push(MigrationFile::new(file_name.clone(), text.as_bytes()));
    let with_new_all: Vec<PackageMigrations> =
        all.iter().map(|item| if item.package == owner { with_new.clone() } else { item.clone() }).collect();
    verify(&mut current, &with_new_all, &schema, &owner).with_context(|| {
        format!(
            "internal error: the migration that ferrobase generated for {path} does not make the tables that the schema wants, so it was not written. This is a bug of ferrobase: please report it with the change of the schema"
        )
    })?;

    let stdout = if args.dry_run {
        if args.json {
            let mut value = written_json(&migration, &path, "dry_run");
            value["text"] = Value::String(text);
            document(&value)
        } else {
            text
        }
    } else {
        let dir = dir.with_context(|| format!("the package {owner} has no directory"))?;
        write_new(&dir.join("migrations"), &file_name, &text)?;
        if args.json { document(&written_json(&migration, &path, "written")) } else { format!("{path}\n") }
    };
    let stderr = if args.json { String::new() } else { warnings(&migration, &path) };
    Ok(Outcome { code: 0, stdout, stderr })
}

/// The name of the temporary file of [`write_new`] for `file_name`. The dev watcher gives a name that starts with
/// `.~` no class. A batch for this file before the link exists would run the backend procedure with the old migrations.
pub(crate) fn temporary_name(file_name: &str) -> String {
    format!(".~{file_name}.{}.tmp", std::process::id())
}

/// Writes a new file in `dir`; an existing file is never overwritten. The text goes to a temporary
/// file first (its name does not end in `.sql`, so the runner ignores it), is synced, and is then
/// linked to its name, which fails when the name exists. So a crash or a full disk never leaves a
/// partial migration file. The temporary file is removed on every path.
fn write_new(dir: &Path, file_name: &str, text: &str) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let target = dir.join(file_name);
    let temporary = dir.join(temporary_name(file_name));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .with_context(|| format!("cannot create {}", temporary.display()))?;
    let result = (|| {
        std::io::Write::write_all(&mut file, text.as_bytes()).with_context(|| format!("cannot write {}", temporary.display()))?;
        file.sync_all().with_context(|| format!("cannot write {}", temporary.display()))?;
        std::fs::hard_link(&temporary, &target).with_context(|| format!("cannot create {}", target.display()))
    })();
    drop(file);
    // This call made the temporary file, so it removes it; a failure to remove it is reported only when all else worked.
    let removed = std::fs::remove_file(&temporary);
    result?;
    removed.with_context(|| format!("cannot remove the temporary file {}", temporary.display()))
}

/// Applies the new file on top of the current database and compares the package's tables with the
/// tables that the schema wants.
fn verify(current: &mut Current, packages: &[PackageMigrations], schema: &Schema, package: &PackageName) -> anyhow::Result<()> {
    current.apply(packages)?;
    let (now, wanted) = current.parts(schema, package)?;
    let differences = compare(&now, &wanted);
    if !differences.is_empty() {
        let lines: Vec<String> = differences.iter().map(ToString::to_string).collect();
        bail!("after the migration: {}", lines.join("; "));
    }
    Ok(())
}

fn written_json(migration: &Migration, path: &str, status: &str) -> Value {
    let (down, reason) = match &migration.down {
        Down::Statements(_) => ("written", Value::Null),
        Down::Omitted(reason) => ("omitted", Value::String(reason.clone())),
    };
    json!({
        "status": status,
        "path": path,
        "statements": migration.up.len(),
        "losesOnUp": migration.loses_on_up,
        "losesOnDown": migration.loses_on_down,
        "down": down,
        "downOmittedReason": reason,
        "fills": migration.fills,
        "downFills": migration.down_fills,
    })
}

/// The warning block of a migration that loses data on its up step or has no down section, and a note
/// for each search index that its up or down step fills (the fill reads every row of the table: spec section 7.3).
fn warnings(migration: &Migration, path: &str) -> String {
    let mut text = String::new();
    if !migration.loses_on_up.is_empty() {
        let _ = writeln!(text, "warning: the up step of {path} loses the data of: {}", migration.loses_on_up.join(", "));
    }
    if let Down::Omitted(reason) = &migration.down {
        let _ = writeln!(text, "warning: {path} has no down section, so `migrate down` cannot reverse it: {reason}");
    }
    for table in &migration.fills {
        let _ = writeln!(text, "note: the up step of {path} fills the search index of {table}: it reads every row of the table");
    }
    for table in &migration.down_fills {
        let _ = writeln!(text, "note: the down step of {path} fills the search index of {table}: it reads every row of the table");
    }
    text
}

/// The outcome of a change that needs decisions: each path, why, and the flags of each alternative.
fn needs_decision(args: &GenerateArgs, needed: &[Needed]) -> Outcome {
    // When each decision has one alternative, the complete command can be printed.
    let command = needed.iter().all(|needed| needed.alternatives.len() == 1).then(|| {
        let mut command = generate_command(&args.app, &args.package, &args.name);
        let given = args.flags.pairs().into_iter().map(|(flag, value)| format!("{flag} {value}"));
        let new = needed.iter().flat_map(|needed| needed.alternatives[0].flags.iter().cloned());
        for flag in given.chain(new) {
            command.push(' ');
            command.push_str(&shell_flag(&flag));
        }
        command
    });
    if args.json {
        let decisions: Vec<Value> = needed
            .iter()
            .map(|needed| {
                let alternatives: Vec<Value> = needed
                    .alternatives
                    .iter()
                    .map(|alternative| json!({"flags": alternative.flags, "explanation": alternative.explanation}))
                    .collect();
                json!({"path": needed.path.to_string(), "reason": needed.reason, "alternatives": alternatives})
            })
            .collect();
        let value = json!({"status": "needs_decision", "decisions": decisions, "command": command});
        return Outcome { code: NEEDS_DECISION, stdout: document(&value), stderr: String::new() };
    }
    let mut text = String::from(
        "the change needs a decision: for each path, pass the flags of one alternative and run the command again. No file was written.\n",
    );
    for needed in needed {
        let _ = writeln!(text, "\n{}: {}", needed.path, needed.reason);
        for alternative in &needed.alternatives {
            let flags: Vec<String> = alternative.flags.iter().map(|flag| shell_flag(flag)).collect();
            let _ = writeln!(text, "  {}", flags.join(" "));
            let _ = writeln!(text, "      {}", alternative.explanation);
        }
    }
    if let Some(command) = command {
        let _ = writeln!(text, "\nrun: {command}");
    }
    Outcome { code: NEEDS_DECISION, stdout: String::new(), stderr: text }
}

/// Compares, for the app (the table `users` against `users.ts`) and each package of the app (or one of them, `app`
/// included), the tables that its migration files make with the tables that its schema wants. Touches no data directory.
///
/// # Errors
///
/// A package that is not there, a schema that does not load, and migration files that the runner
/// refuses (a bad name, a gap, a duplicate, a file that does not parse or whose SQL fails).
pub async fn check(app: &Path, package: Option<&str>, json: bool) -> anyhow::Result<Outcome> {
    let rust = crate::rust_packages::compiled_in()?;
    let packages = base_set(app, &mut BTreeSet::new(), &rust).await?;
    // `--package app` checks the app's migrations (the table `users`) against `users.ts`, and no package.
    let listed: Vec<&Package> = match package {
        Some(APP_PACKAGE) => Vec::new(),
        Some(name) => vec![find_package(&packages, app, name)?],
        None => packages.iter().collect(),
    };
    let schema = crate::schema::compiled_schemas(app, &packages, &crate::core_package::ManagerRoles::NONE).await?.0;
    let all = all_migrations(app, &packages)?;
    let app_has_files = all.iter().any(|migrations| migrations.package.is_app() && !migrations.files.is_empty());
    let current = Current::build(owners(&packages), &all)?;
    // The app part comes first, as the app's files run before the packages. It is checked also when the app has no
    // `users.ts` and no file: then `users` must be as the built-in files make it.
    let mut owners_checked: Vec<PackageName> = Vec::new();
    if package.is_none_or(|name| name == APP_PACKAGE) {
        owners_checked.push(PackageName::app());
    }
    owners_checked.extend(listed.iter().map(|package| package.name.clone()));
    let mut differing = Vec::new();
    for owner in &owners_checked {
        let (now, wanted) = current.parts(&schema, owner)?;
        let differences = compare(&now, &wanted);
        if !differences.is_empty() {
            differing.push((owner, differences.iter().map(ToString::to_string).collect::<Vec<_>>()));
        }
    }
    if differing.is_empty() {
        let stdout = if json {
            document(&json!({"status": "ok"}))
        } else {
            // The app is named when it was asked for, or when it has a `users.ts` or a file, so that an app with neither has
            // the text of before.
            let asked = package == Some(APP_PACKAGE);
            let named = |owner: &&PackageName| !owner.is_app() || asked || app_has_files || !schema.app_user_fields().is_empty();
            let names: Vec<&str> = owners_checked.iter().filter(named).map(PackageName::as_str).collect();
            format!("the migrations match the schema: {}\n", if names.is_empty() { "no packages".to_string() } else { names.join(", ") })
        };
        return Ok(Outcome::success(stdout));
    }
    if json {
        let packages: Vec<Value> =
            differing.iter().map(|(owner, differences)| json!({"package": owner.as_str(), "differences": differences})).collect();
        return Ok(Outcome { code: 1, stdout: document(&json!({"status": "differences", "packages": packages})), stderr: String::new() });
    }
    let mut text = String::new();
    for (owner, differences) in &differing {
        if owner.is_app() {
            let _ = writeln!(text, "error: the migrations of the app do not match {}:", ferrobase_build::USERS_FILE);
        } else {
            let _ = writeln!(text, "error: the migrations of package {owner} do not match packages/{owner}/schema.ts:");
        }
        for difference in differences {
            let _ = writeln!(text, "  {difference}");
        }
        let _ = writeln!(text, "run: {}", generate_command(app, owner.as_str(), "<name>"));
    }
    Ok(Outcome { code: 1, stdout: String::new(), stderr: text })
}

/// The database file of a data directory.
pub(crate) fn database_file(data: &Path) -> anyhow::Result<PathBuf> {
    let file = data.join("db").join("data.sqlite");
    if !file.is_file() {
        bail!("there is no database at {}: no server has run on the data directory {}", file.display(), data.display());
    }
    Ok(file)
}

/// RFC 3339 in UTC with milliseconds, from milliseconds since the epoch.
fn rfc3339(conn: &Connection, ms: i64) -> anyhow::Result<String> {
    Ok(conn
        .query_row("SELECT strftime('%Y-%m-%dT%H:%M:%S', ?1 / 1000, 'unixepoch') || printf('.%03dZ', ?1 % 1000)", [ms], |row| row.get(0))?)
}

/// Lists the applied and the pending migrations of core and each package, in the order that `serve` runs them: core,
/// then the packages in dependency order (the first line is `order: core, …`, the JSON has `"order"`). When the set
/// fails its check, the order is not known: the line is `order: unavailable`, the JSON `"order": null` with `"errors"`,
/// and the packages are listed in name order. It opens the database read-only and takes no lock, so it runs beside a
/// server; it never creates the database.
///
/// # Errors
///
/// A data directory with no database, a database or a ledger that cannot be read, and a migration file
/// with a bad name.
pub async fn status(app: &Path, data: &Path, json: bool) -> anyhow::Result<Outcome> {
    let file = database_file(data)?;
    let mut all = vec![core_package::migrations(), crate::app_users::app_migrations(app)?];
    // A set that fails its check still has migrations to list: the errors are shown, and the packages are in name order.
    let rust = crate::rust_packages::compiled_in()?;
    let (order, errors) = match base_set(app, &mut BTreeSet::new(), &rust).await {
        Ok(packages) => {
            for package in &packages {
                all.push(migrations_of(package)?);
            }
            let order =
                std::iter::once(BUILTIN_PACKAGE).chain(packages.iter().map(|package| package.name.as_str())).map(str::to_string).collect();
            (Some::<Vec<String>>(order), Vec::new())
        }
        Err(error) => {
            // The directories that can be packages are listed, and the entries that cannot are in `errors` (`base_set`
            // reports them from the same scan). Only an app directory that is not there fails the scan, and then
            // `base_set` has said so in `errors` and there is nothing to list.
            let (listed, _) = crate::app::packages_and_failures(app).unwrap_or_default();
            for entry in listed {
                all.push(PackageMigrations::from_dir(entry.name, &entry.dir.join("migrations"))?);
            }
            (None, format!("{error:#}").lines().map(str::to_string).collect())
        }
    };
    let conn = connection::open_with_flags(&file, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .with_context(|| format!("cannot open {} to read", file.display()))?;
    let statuses = ferrobase_migrate::status(&conn, &all)?;
    // The app is listed only when it has a file or a ledger row: an app with no `users.ts` has the output of before.
    let app_listed = statuses.iter().any(|status| status.package.is_app() && !(status.applied.is_empty() && status.pending.is_empty()));
    let order = order.map(|mut order| {
        if app_listed {
            order.insert(1, APP_PACKAGE.to_string());
        }
        order
    });
    let mut packages_json = Vec::new();
    let mut text = match &order {
        Some(order) => format!("order: {}\n", order.join(", ")),
        None => "order: unavailable\n".to_string(),
    };
    for error in &errors {
        let _ = writeln!(text, "error: {error}");
    }
    for (status, migrations) in statuses.iter().zip(&all) {
        if status.package.is_app() && !app_listed {
            continue;
        }
        let _ = writeln!(text, "{}", status.package);
        let mut applied = Vec::new();
        for item in &status.applied {
            let checksum = if item.checksum_ok {
                "ok"
            } else if migrations.files.iter().any(|file| file.name == item.name) {
                "changed"
            } else {
                "missing"
            };
            let at = rfc3339(&conn, item.applied_at)?;
            let _ = writeln!(text, "  applied  {}  {at}  checksum: {checksum}", item.name);
            applied.push(json!({"name": item.name, "appliedAt": at, "checksum": checksum}));
        }
        let data_steps: Vec<String> = migrations.files.iter().filter(|file| file.data.is_some()).map(MigrationFile::data_name).collect();
        for name in &status.pending {
            let step = migrations.files.iter().find(|file| &file.name == name && file.data.is_some());
            match step {
                Some(file) => {
                    let _ = writeln!(text, "  pending  {name}  (data step: {})", file.data_name());
                }
                None => {
                    let _ = writeln!(text, "  pending  {name}");
                }
            }
        }
        packages_json.push(json!({
            "package": status.package.as_str(),
            "applied": applied,
            "pending": status.pending,
            "dataSteps": data_steps,
        }));
    }
    let stdout = if json {
        let mut value = json!({"status": if errors.is_empty() { "ok" } else { "error" }, "order": order, "packages": packages_json});
        if !errors.is_empty() {
            value["errors"] = json!(errors);
        }
        document(&value)
    } else {
        text
    };
    // The listing is complete, but a set that fails its check is a failure for a script.
    Ok(Outcome { code: u8::from(!errors.is_empty()), stdout, stderr: String::new() })
}

/// The pool of the data steps of `migrate down`: the server code of the app, built and loaded as `serve` loads it, with
/// no database. It has two write runtimes and a server session, because the pool refuses a bundle with jobs or `after`
/// hooks when it has none (as `backend::check_load`).
pub(crate) async fn steps_pool(app: &Path, data: &Path) -> anyhow::Result<std::sync::Arc<ferrobase_js::Pool>> {
    // The operator packages of the data directory are in the set, as `serve` loads it (ruling 36 of plan 4c); the npm ones
    // load from the tree of the lock, which `down` made before it opened the database.
    let operator = crate::operation::record::operator_rows(data)?;
    let app =
        crate::app::App::load_in(app, data, &crate::core_package::ManagerRoles::NONE, crate::rust_packages::compiled_in()?, &operator)
            .await?;
    // The most loaded size of the layers of the data directory, as `serve` on it loads the code (G148).
    let layers = crate::serve_settings::layers(data, Some(&app.dir), None, &crate::AuthStart::default())?;
    let loaded_mb = crate::serve_settings::loaded_memory_max_mb_of(&layers, &crate::serve_settings::registry()?)?;
    let mut settings = ferrobase_js::PoolSettings { write_runtimes: 2, server_sessions: 1, shared_threads: 1, ..Default::default() };
    settings.runtime.loaded_memory_max_bytes = loaded_mb.saturating_mul(1024 * 1024);
    let mut read = BTreeSet::new();
    let bundle = crate::backend::build_server(&app, &mut read, settings.runtime.loaded_memory_max_bytes).await?;
    // The catalogue only: a data step loads against it; the settings of the packages are not needed. `migrate down` runs
    // with no server, so its pool has counts of its own.
    let settings = app.pool_settings(settings, Default::default(), &ferrobase_js::EngineCounts::new())?;
    // The data steps run on the write runtimes, never as a route call: the pool has no route memory to cut.
    let bundle = crate::backend::without_route_memory(bundle);
    crate::backend::start_pool(bundle, app.schema.clone(), settings, std::sync::Arc::new(ferrobase_data::SystemTimer)).await
}

/// Refuses to reverse a package while another package with applied migrations requires it: the dependant is reversed
/// first. Only the manifest of each applied package is read, as for `down` itself, so a failing set does not block the
/// way back. A package whose manifest cannot be read (or whose directory is gone) cannot be shown to not need `package`:
/// it counts as a dependant, and the refusal names it. A Rust package of the binary (`rust`) has no directory: its
/// required peers come from its decl.
async fn refuse_while_required(
    app: &Path,
    conn: &Connection,
    package: &Package,
    rust: &ferrobase_packages::rust_package::RustPackages,
) -> anyhow::Result<()> {
    // A ledger of an older Ferrobase names its built-in package `core`: the loop below would read that as a package whose
    // manifest is gone, and refuse with `package_required_by`. The one clear refusal comes first.
    ferrobase_migrate::refuse_old_builtin_ledger(conn).map_err(|error| anyhow::anyhow!("{}: {error}", error.code()))?;
    let has_ledger =
        conn.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name = '_migrations')", [], |row| row.get::<_, bool>(0))?;
    if !has_ledger {
        return Ok(());
    }
    let applied: Vec<String> = conn
        .prepare("SELECT DISTINCT package FROM _migrations ORDER BY package")?
        .query_map([], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    // The built-in package and the app require no package (the app's files change only `users`).
    let others = applied.iter().filter(|name| ![package.name.as_str(), BUILTIN_PACKAGE, APP_PACKAGE].contains(&name.as_str()));
    for name in others {
        let manifest = match rust.find(name) {
            Some(found) => ferrobase_packages::rust::compile_rust(found.decl())?,
            None => match find_one_package(app, name).await {
                Ok(other) => other.manifest,
                // It may require this package, and its tables may reference the tables of this one: it is not skipped.
                Err(error) => bail!(
                    "package_required_by: the package {name} has applied migrations and its manifest cannot be read ({error:#}), so ferrobase cannot tell that it does not require {}: fix {name} or reverse it first",
                    package.name
                ),
            },
        };
        if manifest.required_peers().contains(&package.name.as_str()) {
            bail!(
                "package_required_by: the package {name} requires {}, and it has applied migrations: reverse {name} first (`ferrobase migrate down --package {name} --to none`)",
                package.name
            );
        }
    }
    Ok(())
}

/// Reverses the applied migrations of a package that come after `to` (a file name with or without
/// `.sql`, or `none` for all of them). It takes the data-directory lock, as `serve` does.
///
/// # Errors
///
/// The core package or a package that is not there, a data directory with no database or that a
/// server holds, a target that is not applied, a migration with no down section, and a down step
/// that fails (then nothing is changed).
pub async fn down(app: &Path, data: &Path, package: &str, to: &str, json: bool) -> anyhow::Result<Outcome> {
    refuse_core(package)?;
    if package == APP_PACKAGE {
        return down_app(app, data, to, json);
    }
    let rust = crate::rust_packages::compiled_in()?;
    refuse_rust(package, &rust)?;
    // The dependants of the package go first (spec ruling 10).
    let package = find_one_package(app, package).await?;
    let file = database_file(data)?;
    let _lock = crate::lock_data_dir(data)?;
    let migrations = migrations_of(&package)?;
    let has_steps = migrations.files.iter().any(|file| file.data.is_some());
    // A data step loads the server code of the set, whose npm packages load from the tree of the lock: an operation with no
    // server that died can leave another tree. It is made again under the lock, before the database is opened, so a stop
    // (`package_store_missing`) changes nothing.
    if has_steps {
        crate::seed_run::off_the_workers(|| crate::operation::steps::tree_of_the_lock(data, app))?;
    }
    let mut conn = open_for_down(&file)?;
    refuse_while_required(app, &conn, &package, &rust).await?;
    let target = if to == "none" { None } else { Some(to.to_string()) };
    let reversed = if has_steps {
        let pool = steps_pool(app, data).await?;
        let limit = ServerCodeSettings::default().migration_step_limit;
        // The runner waits for the lease of a runtime: it runs on a blocking thread, and so does the drop of the pool.
        ferrobase_log::spawn_blocking(move || {
            let mut steps = PoolDataSteps { pool, limit };
            let reversed = down_in(&mut conn, &migrations, target.as_deref(), Some(&mut steps), &core_package::migrations());
            drop(steps);
            reversed
        })
        .await
        .context("the data steps of the migrations did not end")??
    } else {
        down_in(&mut conn, &migrations, target.as_deref(), None, &core_package::migrations())?
    };
    let note = format!(
        "note: the next `serve` applies the pending migrations of package {name} again. To leave them out, delete their files and undo their change in packages/{name}/schema.ts: until the schema and the migrations agree, `serve` refuses to start.\n",
        name = package.name
    );
    Ok(reversed_outcome(&reversed, &package.name, json, note))
}

/// The connection of `down`. No pragma here: `ferrobase_migrate::down` writes only in the runner's transaction procedure,
/// which turns recursive triggers on (test: `the_connection_of_down_has_recursive_triggers_on`).
fn open_for_down(file: &Path) -> anyhow::Result<Connection> {
    let conn = connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .with_context(|| format!("cannot open {}", file.display()))?;
    connection::limit_stored_values(&conn).with_context(|| format!("cannot set the limits of {}", file.display()))?;
    Ok(conn)
}

/// `migrate down --package app`: reverses the app's files (`<app>/migrations`). An app file has no data step (the runner
/// refuses one), and no package requires the app, so neither the server code nor another manifest is read.
fn down_app(app: &Path, data: &Path, to: &str, json: bool) -> anyhow::Result<Outcome> {
    let migrations = crate::app_users::app_migrations(app)?;
    let file = database_file(data)?;
    let _lock = crate::lock_data_dir(data)?;
    let mut conn = open_for_down(&file)?;
    let target = if to == "none" { None } else { Some(to) };
    let reversed = down_in(&mut conn, &migrations, target, None, &core_package::migrations())?;
    let note = format!(
        "note: the next `serve` applies the pending migrations of the app again. To leave them out, delete their files and undo their change in {}: until users.ts and the migrations agree, `serve` refuses to start.\n",
        ferrobase_build::USERS_FILE
    );
    Ok(reversed_outcome(&reversed, &PackageName::app(), json, note))
}

/// What `down` prints: the reversed files, and `note` on stderr when one was reversed.
fn reversed_outcome(reversed: &[ferrobase_migrate::Applied], owner: &PackageName, json: bool, note: String) -> Outcome {
    if json {
        let names: Vec<&str> = reversed.iter().map(|item| item.name.as_str()).collect();
        let value = json!({"status": "reversed", "package": owner.as_str(), "reversed": names});
        return Outcome::success(document(&value));
    }
    if reversed.is_empty() {
        return Outcome::success("nothing to reverse\n".to_string());
    }
    let stdout: String = reversed.iter().map(|item| format!("reversed {}/{}\n", item.package, item.name)).collect();
    Outcome { code: 0, stdout, stderr: note }
}

/// Prints the compiled schema of one package, as its `schema.ts` gives it: one line, or indented
/// with `pretty`. The whole app's schema is loaded and validated first.
///
/// # Errors
///
/// A package that is not there or has no `schema.ts`, and a schema that does not load (the error names
/// the file and the reason).
pub async fn print_schema(app: &Path, package: &str, pretty: bool) -> anyhow::Result<Outcome> {
    let rust = crate::rust_packages::compiled_in()?;
    let packages = base_set(app, &mut BTreeSet::new(), &rust).await?;
    refuse_core(package)?;
    let package = packages.iter().find(|candidate| candidate.name.as_str() == package).ok_or_else(|| no_such_package(app, package))?;
    // The text of a Rust package can hold the manager marker: with no roles given, the print fills it with an empty list.
    let (_, texts) = crate::schema::compiled_schemas(app, &packages, &crate::core_package::ManagerRoles::NONE).await?;
    let Some((_, text)) = texts.into_iter().find(|(name, _)| *name == package.name) else {
        bail!("the package {} has no packages/{}/schema.ts", package.name, package.name);
    };
    let stdout = if pretty {
        let value: Value = ferrobase_json::from_str(&text).context("the compiled schema is not JSON")?;
        format!("{}\n", serde_json::to_string_pretty(&value)?)
    } else {
        format!("{}\n", text.trim_end())
    };
    Ok(Outcome::success(stdout))
}

/// Prints core's compiled schema exactly as the binary embeds it: the bytes of
/// `crates/ferrobase/core/schema.compiled.json`.
#[must_use]
pub fn print_core_schema() -> Outcome {
    Outcome::success(core_package::COMPILED_SCHEMA.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_word_with_a_character_that_a_shell_reads_is_quoted() {
        assert_eq!(shell_word("notes.title:notes.name"), "notes.title:notes.name");
        assert_eq!(shell_word("notes.priority=<value>"), "'notes.priority=<value>'");
        assert_eq!(shell_word("notes.state=it's"), r"'notes.state=it'\''s'");
        assert_eq!(shell_flag("--backfill notes.state=a b"), "--backfill 'notes.state=a b'");
    }

    #[test]
    fn write_new_never_overwrites_and_leaves_no_temporary_file() {
        let dir = ferrobase_testlog::private_tempdir();
        std::fs::write(dir.path().join("0002_x.sql"), "old").expect("write");
        assert!(write_new(dir.path(), "0002_x.sql", "new").is_err());
        assert_eq!(std::fs::read_to_string(dir.path().join("0002_x.sql")).expect("read"), "old");
        write_new(dir.path(), "0003_y.sql", "text").expect("written");
        assert_eq!(std::fs::read_to_string(dir.path().join("0003_y.sql")).expect("read"), "text");
        let mut names: Vec<String> = std::fs::read_dir(dir.path())
            .expect("list")
            .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["0002_x.sql", "0003_y.sql"]);
    }

    #[test]
    fn a_name_is_lower_case_letters_digits_and_underscores() {
        assert!(valid_name("add_pinned2"));
        for bad in ["", "Add", "a-b", "a b", "a.sql", "ä"] {
            assert!(!valid_name(bad), "{bad}");
        }
    }

    /// A migration that does not give the wanted tables is refused by the check that runs before the
    /// file is written.
    #[test]
    fn verify_refuses_a_migration_that_does_not_make_the_wanted_tables() {
        let schema = core_package::schema(&[]).expect("core");
        let package = PackageName::parse("notes").expect("name");
        let empty = PackageMigrations { package: package.clone(), files: Vec::new(), private_tables: None };
        let mut current = Current::build(BTreeSet::new(), std::slice::from_ref(&empty)).expect("build");
        let mut wrong = empty.clone();
        wrong
            .files
            .push(MigrationFile::new("0001_wrong.sql", "-- ferrobase migration, format 1\n-- up\nCREATE TABLE notes_x (id TEXT);\n"));
        let error = verify(&mut current, &[wrong], &schema, &package).expect_err("refused");
        assert!(error.to_string().contains("notes_x"), "{error}");
    }

    /// A migration that fills a search index says that it reads every row of the table (spec section 7.3).
    #[test]
    fn a_fill_is_named_in_the_warnings_and_in_the_json() {
        let migration = Migration {
            up: vec!["SELECT 1;".into()],
            down: Down::Statements(Vec::new()),
            loses_on_up: Vec::new(),
            loses_on_down: Vec::new(),
            reads_json_on_down: Vec::new(),
            fills: vec!["notes_notes".into()],
            down_fills: vec!["notes_memos".into()],
            files_on_up: Vec::new(),
            files_on_down: Vec::new(),
        };
        let path = "packages/notes/migrations/0002_search.sql";
        assert_eq!(
            warnings(&migration, path),
            "note: the up step of packages/notes/migrations/0002_search.sql fills the search index of notes_notes: it reads every row of the table\n\
             note: the down step of packages/notes/migrations/0002_search.sql fills the search index of notes_memos: it reads every row of the table\n"
        );
        assert_eq!(written_json(&migration, path, "written")["fills"], json!(["notes_notes"]));
        assert_eq!(written_json(&migration, path, "written")["downFills"], json!(["notes_memos"]));
        let none = Migration { fills: Vec::new(), down_fills: Vec::new(), ..migration };
        assert_eq!(warnings(&none, path), "");
        assert_eq!(written_json(&none, path, "written")["fills"], json!([]));
        assert_eq!(written_json(&none, path, "written")["downFills"], json!([]));
    }
}
