//! `ferrobase config`: show the settings of a start with the source of each value.
//!
//! `show` changes nothing on disk (spec ruling 38): it makes no data directory and no key file, and opens no database.
//! It reads the layers as `serve` does, checks them, and prints each key of the registry with its value and its source.
//! A secret is named with its source and its text is never read here. A stored secret comes from the list of the control
//! socket, or from the read-only offline list (it reads keys and times, never a value).
use std::{
    collections::BTreeSet,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
};

use ferrobase_auth::settings::{AuthSettings, SettingKind};
use ferrobase_config::{KeyInfo, Layers, PackageKey, Place, Raw, Registry, Source};
use ferrobase_mail::smtp::Security;
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::{
    AuthStart, ServerCodeFlags, ServerCodeSettings,
    app::Package,
    auth_command::{DirectInputs, failure as answer_failure, read_secret_file, read_stdin, scrub_secrets, secure_data, send},
    backup_settings::BackupSettings,
    build_command::{json_line, printable_lines},
    file_settings::FileSettings,
    log_settings::LogSettings,
    mail_settings::{MailSettings, MailTransport},
    migrate::Outcome,
    push_settings::{PushSettings, PushTransport},
    serve_settings::{self, ServeGiven, ServeValues},
    tls_settings::TlsSettings,
    upgrade_settings::UpgradeSettings,
};

/// The subcommands of `ferrobase config`.
#[derive(Debug, Clone, clap::Subcommand)]
pub enum ConfigCommand {
    /// Print each key with its value and the source of the value, in key order: `<key> = <value>  # <source>`. A value
    /// that the server derives from other settings is `<derived: value>`. A secret is `<key>: secret  # <source>`, or
    /// `<key>: not set`; its source is `the database (set <time> by <actor>)`, `<NAME> of the process environment` or
    /// `<NAME> of the .env file`, and a stored value that an env hides is marked `(the stored value is hidden)`. Its text
    /// is never printed. When the stored secrets cannot be read, the other keys are printed and the exit is 1. Nothing is
    /// made or changed on disk. Exit 0: done. Exit 1: `error:` on stderr. With --json stdout holds `{"keys": [{key, value, source}]}`, or `{"ok": false, "error": {code,
    /// message}}`.
    Show {
        /// The flags of the command.
        #[command(flatten)]
        common: ConfigCommon,
    },
    /// The stored secrets: the values of the secret keys that no env gives. A value comes from stdin or a file, never
    /// from an argument, and is never printed. Through the control socket when a server runs on --data, else directly
    /// (`list` reads the keys and times with no master key and writes nothing). Exit 0: done. Exit 1: an error. Exit 2:
    /// a usage error.
    Secret {
        /// The secret command.
        #[command(subcommand)]
        command: SecretCommand,
    },
}

/// The commands of `ferrobase config secret`.
#[derive(Debug, Clone, clap::Subcommand)]
pub enum SecretCommand {
    /// Store the value of a secret key. The value is one of stdin (one trailing line feed is removed) and a file. For a key
    /// that holds a list of items (`packages.npmTokens`) the value is one item `<host>=<token>`: it replaces the item of
    /// the same host, else it joins the list.
    #[command(group(clap::ArgGroup::new("value").required(true).multiple(false).args(["value_stdin", "value_file"])))]
    Set {
        /// The flags of the command.
        #[command(flatten)]
        common: ConfigCommon,
        /// The key, such as `mail.smtpPassword`.
        key: String,
        /// Read the value from stdin.
        #[arg(long)]
        value_stdin: bool,
        /// Read the value from this file; a warning when the group or others can read it.
        #[arg(long, value_name = "PATH")]
        value_file: Option<PathBuf>,
    },
    /// Remove the stored value of a key. `{"removed": true}` when a row went. For a key that holds a list of items
    /// (`packages.npmTokens`), a host removes the one item of that host and no host removes the whole list.
    Remove {
        /// The flags of the command.
        #[command(flatten)]
        common: ConfigCommon,
        /// The key.
        key: String,
        /// The host of the item to remove from a list key.
        host: Option<String>,
    },
    /// List each secret key with its source, and the keys and times of the stored rows; never a value. A stored row
    /// whose key the server does not read any more is marked unknown.
    List {
        /// The flags of the command.
        #[command(flatten)]
        common: ConfigCommon,
    },
}

/// The flags that each `config` command takes.
#[derive(Debug, Clone, clap::Args)]
pub struct ConfigCommon {
    /// The data directory, for its configuration file and .env file. It is read, never made or changed.
    #[arg(long)]
    pub data: PathBuf,
    /// Print one JSON object.
    #[arg(long)]
    pub json: bool,
    /// The app directory, for the `ferrobase` key of its package.json.
    #[arg(long)]
    pub app: Option<PathBuf>,
    /// The public URL, as for `serve`.
    #[arg(long, value_name = "URL")]
    pub public_url: Option<String>,
    /// The .env file; the default is `<data>/.env` when it exists.
    // `help` keeps the backticks of rustdoc out of `--help`; so below.
    #[arg(long, value_name = "PATH", help = "The .env file; the default is <data>/.env when it exists")]
    pub env_file: Option<PathBuf>,
    /// The configuration file; the default is `<data>/ferrobase.toml` when it exists.
    #[arg(long, value_name = "PATH", help = "The configuration file; the default is <data>/ferrobase.toml when it exists")]
    pub config: Option<PathBuf>,
}

/// One line of the output. `GET operator/settings` reads the same entries (`config_view`).
pub(crate) enum Entry {
    /// A key with a value.
    Value {
        key: String,
        value: Value,
        /// The value of `package.json`: the line shows its JSON text, not TOML.
        json_text: bool,
        /// The server derives the value from other settings (no layer gave one).
        derived: bool,
        source: Source,
    },
    /// A secret: its source, or none when it is not set. `empty` is true for a set value with no text (only its length
    /// is read, never its text).
    Secret {
        key: String,
        source: Option<String>,
        empty: bool,
        /// A stored value exists and an env value hides it.
        hidden: bool,
        /// The stored secrets could not be read, so a missing source is not "not set".
        unread: bool,
    },
}

/// Runs a `config` command. A failure is the outcome with exit code 1, so that `--json` has its own shape.
///
/// # Errors
/// None: each failure of a load is in the outcome.
pub async fn run(command: ConfigCommand, registry: Registry) -> anyhow::Result<Outcome> {
    match command {
        ConfigCommand::Show { common } => Ok(show(&common, &registry).await),
        ConfigCommand::Secret { command } => Ok(secret(command, registry).await),
    }
}

/// `config secret`: one request of the control socket (or the direct path), then its answer as text or JSON. The value of
/// a `set` is read into `Zeroizing`, goes in the request line only, and the line is scrubbed after the send. It is never
/// printed.
async fn secret(command: SecretCommand, registry: Registry) -> Outcome {
    let (common, wrote) = match &command {
        SecretCommand::Set { common, .. } | SecretCommand::Remove { common, .. } => (common, true),
        SecretCommand::List { common } => (common, false),
    };
    let answer = secret_answer(&command, common, registry, wrote, true).await;
    let ok = answer["ok"] == true;
    if common.json {
        return Outcome { code: u8::from(!ok), stdout: json_line(&answer), stderr: String::new() };
    }
    if !ok {
        let (code, message) = (answer["error"]["code"].as_str().unwrap_or("storage"), answer["error"]["message"].as_str().unwrap_or(""));
        return Outcome { code: 1, stdout: String::new(), stderr: format!("error: {code}: {}\n", printable_lines(message)) };
    }
    Outcome { code: 0, stdout: secret_text(&command, &answer["result"]), stderr: String::new() }
}

/// The warning of a command that lists keys, for an app that does not load.
const PACKAGE_KEYS_UNLISTED: &str = "the keys of the packages are not listed, as the app does not load";

/// Adds the settings and secrets of each package of the app (`--app`, else the current directory) and of each operator
/// package of the data directory (its stored manifest in `_packages`, plan 4c: a package that an operation installed) to
/// `registry`, so that a command names a secret as `pkg.<package>.<key>`.
async fn with_package_keys(common: &ConfigCommon, registry: &Registry) -> anyhow::Result<Registry> {
    let mut registry = registry.clone();
    let dir = common.app.clone().unwrap_or_else(|| PathBuf::from("."));
    let rust = crate::rust_packages::compiled_in()?;
    let mut added = BTreeSet::new();
    for package in crate::app::base_set(&dir, &mut BTreeSet::new(), &rust).await? {
        let name = package.name.as_str();
        let settings = package.manifest.config.keys().map(|key| PackageKey { key: key.clone(), secret: false });
        let secrets = package.manifest.secrets.keys().map(|key| PackageKey { key: key.clone(), secret: true });
        registry.add_package_keys(name, &settings.chain(secrets).collect::<Vec<_>>())?;
        added.insert(name.to_string());
    }
    let data = common.data.clone();
    // A read that makes no file: `config show` and `secret list` write nothing (spec ruling 38).
    let operator = ferrobase_log::spawn_blocking(move || crate::operation::record::operator_rows_unchanged(&data)).await??;
    for row in operator.iter().filter(|row| !added.contains(&row.name)) {
        let manifest: ferrobase_packages::manifest::CompiledManifest =
            anyhow::Context::with_context(ferrobase_json::from_str(&row.manifest), || {
                format!("the stored manifest of the package {} does not read", row.name)
            })?;
        let settings = manifest.config.keys().map(|key| PackageKey { key: key.clone(), secret: false });
        let secrets = manifest.secrets.keys().map(|key| PackageKey { key: key.clone(), secret: true });
        registry.add_package_keys(&row.name, &settings.chain(secrets).collect::<Vec<_>>())?;
    }
    Ok(registry)
}

/// `warn_unlisted` is false for `config show`, which gives the warning of an app that does not load itself.
async fn secret_answer(command: &SecretCommand, common: &ConfigCommon, registry: Registry, wrote: bool, warn_unlisted: bool) -> Value {
    // The manifests of the app are read for a package key only: a core secret needs none, and an app that does not load
    // must not stop it. A `list` goes on with the core keys and says why the package keys are missing.
    let registry = match command {
        SecretCommand::Set { key, .. } | SecretCommand::Remove { key, .. } if !key.starts_with("pkg.") => registry,
        _ => match with_package_keys(common, &registry).await {
            Ok(with_packages) => with_packages,
            Err(error) if matches!(command, SecretCommand::List { .. }) => {
                if warn_unlisted {
                    tracing::warn!("{PACKAGE_KEYS_UNLISTED}: {error:#}");
                }
                registry
            }
            Err(error) => return answer_failure("invalid_request", &format!("{error:#}")),
        },
    };
    let inputs = DirectInputs::new(&common.app, &common.public_url, &common.env_file, &common.config, registry.clone());
    // A refusal that the CLI can decide makes nothing: not the data directory, not the lock, not a key file.
    if let Some(refusal) = refuse_before_send(command, &common.data, &inputs.secret_keys) {
        return refusal;
    }
    let mut line = match secret_request(command) {
        Ok(line) => line,
        Err(error) => return answer_failure("invalid_request", &format!("{error:#}")),
    };
    if let Err(refusal) = check_git_token(command, common, &registry, &line) {
        scrub_secrets(&mut line);
        return refusal;
    }
    // Before the lock file or the database can be made; a `list` makes nothing.
    if wrote && let Err(answer) = secure_data(&common.data) {
        scrub_secrets(&mut line);
        return answer;
    }
    let (answer, _lost) = send(&common.data, &line, &inputs).await;
    scrub_secrets(&mut line);
    answer
}

/// The refusal of a `set` of a `packages.gitTokens` item whose host a start would refuse (not built in, and no item of
/// `packages.gitHosts`): the store would take it, and the next start or operation would fail on it. The hosts are those
/// of the settings that this command reads (env, `.env` file, configuration file, stored settings); a server that
/// starts later has its own environment, which can differ.
fn check_git_token(command: &SecretCommand, common: &ConfigCommon, registry: &Registry, line: &Value) -> Result<(), Value> {
    let SecretCommand::Set { key, .. } = command else { return Ok(()) };
    let Some(item) = line["args"]["value"].as_str().filter(|_| key == "packages.gitTokens") else { return Ok(()) };
    let start = AuthStart {
        flags: common.public_url.iter().map(|url| ("http.publicUrl".to_string(), url.clone())).collect(),
        env_file: common.env_file.clone(),
        config: common.config.clone(),
        ..AuthStart::default()
    };
    let layers = serve_settings::layers(&common.data, common.app.as_deref(), None, &start)
        .map_err(|error| answer_failure("invalid_request", &format!("{error:#}")))?;
    crate::npm_settings::check_git_token_item(&layers, registry, item).map_err(|error| {
        let (code, message) = match error.downcast_ref::<crate::StartRefusal>() {
            Some(refusal) => (refusal.code, refusal.message.clone()),
            None => ("invalid_config", format!("{error:#}")),
        };
        answer_failure(code, &message)
    })
}

/// The refusal of a `set` of a key that this binary does not read, and of a `set` or `remove` on a data directory that
/// does not exist (a typo in `--data` must not make a deployment). The first is also a refusal of the server; the CLI
/// says it first so that nothing is made.
fn refuse_before_send(command: &SecretCommand, data: &Path, keys: &[String]) -> Option<Value> {
    let (SecretCommand::Set { key, .. } | SecretCommand::Remove { key, .. }) = command else { return None };
    if matches!(command, SecretCommand::Set { .. }) && !keys.contains(key) {
        let message =
            format!("{} is not a secret key of this server; the secret keys are: {}", ferrobase_config::shown_key(key), keys.join(", "));
        return Some(answer_failure("invalid_request", &message));
    }
    if !data.exists() {
        let message = format!("the data directory {} does not exist: nothing was changed", data.display());
        return Some(answer_failure("invalid_request", &message));
    }
    None
}

/// The request line of a secret command. A value comes from stdin or from a file, never from an argument.
fn secret_request(command: &SecretCommand) -> anyhow::Result<Value> {
    let (op, args) = match command {
        SecretCommand::Set { key, value_stdin, value_file, .. } => {
            let value: Zeroizing<String> = match value_file {
                Some(path) if !*value_stdin => {
                    let value = read_secret_file(path, "secret value file")?;
                    warn_if_shared(path);
                    value
                }
                _ => read_stdin("secret value")?,
            };
            ("secret.set", json!({"key": key, "value": value.as_str()}))
        }
        SecretCommand::Remove { key, host: None, .. } => ("secret.remove", json!({"key": key})),
        SecretCommand::Remove { key, host: Some(host), .. } => ("secret.remove", json!({"key": key, "host": host})),
        SecretCommand::List { .. } => ("secret.list", json!({})),
    };
    Ok(json!({"v": ferrobase_auth::control::VERSION, "op": op, "args": args}))
}

/// One `warn` line when the group or others can read the file that holds a secret value.
fn warn_if_shared(path: &Path) {
    if std::fs::metadata(path).is_ok_and(|meta| meta.permissions().mode() & 0o077 != 0) {
        tracing::warn!(path = %path.display(), "the secret value file is readable by its group or others: keep it private, and remove it after use");
    }
}

/// The text of a successful secret command.
fn secret_text(command: &SecretCommand, result: &Value) -> String {
    match command {
        SecretCommand::Set { key, .. } => {
            let restart = if result["restartNeeded"] == true { "; restart the server to apply it" } else { "" };
            format!("stored the secret {}{restart}{}\n", printable_lines(key), secret_notes(result))
        }
        SecretCommand::Remove { key, .. } if result["removed"] == true => format!("removed the secret {}\n", printable_lines(key)),
        SecretCommand::Remove { key, .. } => format!("no stored value for {}\n", printable_lines(key)),
        SecretCommand::List { .. } => result["secrets"].as_array().map_or_default(|secrets| secrets.iter().map(secret_line).collect()),
    }
}

/// `<key>: <source>` with the time and the writer of the stored value, what hides it, and a mark for an unknown key.
fn secret_line(secret: &Value) -> String {
    let text = |field: &str| secret[field].as_str().map(printable_lines);
    let mut line =
        format!("{}: {}", printable_lines(secret["key"].as_str().unwrap_or("")), text("source").unwrap_or_else(|| "not set".into()));
    if let (Some(at), Some(by)) = (secret["updatedAt"].as_i64(), text("updatedBy")) {
        line.push_str(&format!("  # stored at {} by {by}", crate::ota::rfc3339(u64::try_from(at / 1000).unwrap_or(0))));
    }
    line.push_str(&secret_notes(secret));
    if secret["unknown"] == true {
        line.push_str("; unknown: the server does not read this key, remove it");
    }
    line.push('\n');
    line
}

/// What a reader of a secret must know: an env value hides the stored value, and an env value can be empty. Without a
/// server, `hiddenBy` is read from the environment of this command, which can differ from that of the server.
fn secret_notes(secret: &Value) -> String {
    let mut notes = String::new();
    if let Some(hidden) = secret["hiddenBy"].as_str() {
        let hidden = printable_lines(hidden);
        notes.push_str(&format!(
            "; the stored value is hidden by {hidden}, so the server keeps using that value (with no server running, {hidden} is \
             read from the environment of this command)"
        ));
    }
    if secret["empty"] == true {
        notes.push_str("; the value in use is empty");
    }
    notes
}

/// Adds what the stored secrets say to the secret entries: a stored value is the source of a key that no env gives, and a
/// stored value that an env gives is hidden. The list comes from the socket of a running server, else from the read-only
/// offline read. Gives the error answer of a list that cannot be read; then each secret with no source is `unread`.
async fn apply_stored(entries: &mut [Entry], common: &ConfigCommon, registry: &Registry) -> Option<Value> {
    if !registry.keys().any(|spec| spec.place == Place::Secret) {
        return None;
    }
    let list = SecretCommand::List { common: common.clone() };
    let answer = secret_answer(&list, common, registry.clone(), false, false).await;
    let Some(views) = answer["result"]["secrets"].as_array().filter(|_| answer["ok"] == true) else {
        for entry in entries.iter_mut() {
            if let Entry::Secret { source: None, unread, .. } = entry {
                *unread = true;
            }
        }
        return Some(answer["error"].clone());
    };
    for entry in entries.iter_mut() {
        let Entry::Secret { key, source, hidden, .. } = entry else { continue };
        let stored = views.iter().find(|view| view["key"] == key.as_str() && view["unknown"] != true);
        let Some((at, by)) = stored.and_then(|view| Some((view["updatedAt"].as_i64()?, view["updatedBy"].as_str()?))) else { continue };
        if source.is_some() {
            *hidden = true;
        } else {
            let time = crate::ota::rfc3339(u64::try_from(at / 1000).unwrap_or(0));
            *source = Some(format!("the database (set {time} by {})", printable_lines(by)));
        }
    }
    None
}

/// The installed set of the app (`--app`, else the current directory) with the operator packages of the data directory, for
/// the keys of the packages. A set that does not load gives no package and a warning, so the core keys are still listed.
async fn installed_packages(common: &ConfigCommon) -> Vec<Package> {
    let dir = common.app.clone().unwrap_or_else(|| PathBuf::from("."));
    let load = async {
        let rust = crate::rust_packages::compiled_in()?;
        let data = common.data.clone();
        // A read that makes no file (spec ruling 38).
        let operator = ferrobase_log::spawn_blocking(move || crate::operation::record::operator_rows_unchanged(&data)).await??;
        crate::app::installed_set(&dir, &mut BTreeSet::new(), &rust, &operator, Some(&common.data)).await
    };
    load.await.unwrap_or_else(|error: anyhow::Error| {
        tracing::warn!("{PACKAGE_KEYS_UNLISTED}: {error:#}");
        Vec::new()
    })
}

async fn show(common: &ConfigCommon, registry: &Registry) -> Outcome {
    let packages = installed_packages(common).await;
    match entries(common, registry, &packages) {
        Ok((mut entries, stream_notes)) => {
            let unread = apply_stored(&mut entries, common, registry).await;
            // Exit 0 and read-only still: the defaults of a typo in `--data` look like a live configuration.
            let mut stderr = if common.data.exists() {
                String::new()
            } else {
                format!(
                    "note: the data directory {} does not exist; only the flags, the environment and the defaults are shown\n",
                    printable_lines(&common.data.display().to_string())
                )
            };
            stderr.push_str(&stream_notes);
            match unread {
                None => Outcome { code: 0, stdout: render(&entries, common.json), stderr },
                Some(error) => unread_outcome(&entries, &error, common.json, stderr),
            }
        }
        Err(error) => failure(&error, common.json),
    }
}

/// The other keys are printed, and the command ends with exit 1 and the error of the list.
fn unread_outcome(entries: &[Entry], error: &Value, json: bool, note: String) -> Outcome {
    let (code, message) = (error["code"].as_str().unwrap_or("storage"), error["message"].as_str().unwrap_or(""));
    if json {
        let answer = json!({
            "ok": false,
            "error": {"code": code, "message": message},
            "keys": entries.iter().map(json_entry).collect::<Vec<_>>(),
        });
        return Outcome { code: 1, stdout: json_line(&answer), stderr: note };
    }
    let stderr = format!("{note}error: {code}: {}\n", printable_lines(message));
    Outcome { code: 1, stdout: render(entries, false), stderr }
}

fn failure(error: &anyhow::Error, json: bool) -> Outcome {
    let message = format!("{error:#}");
    if json {
        let answer = json!({"ok": false, "error": {"code": "invalid_config", "message": message}});
        Outcome { code: 1, stdout: json_line(&answer), stderr: String::new() }
    } else {
        Outcome { code: 1, stdout: String::new(), stderr: format!("error: {}\n", printable_lines(&message)) }
    }
}

/// The values that a start of `serve` would use, to show the default of a key that no layer gives.
struct Defaults {
    serve: ServeValues,
    code: ServerCodeSettings,
    /// The settings of the pool (`ServerCodeSettings::pool`).
    pool: ferrobase_js::PoolSettings,
    auth: AuthSettings,
    files: FileSettings,
    mail: MailSettings,
    push: PushSettings,
    log: LogSettings,
    backup: BackupSettings,
    tls: TlsSettings,
    upgrades: UpgradeSettings,
    /// The default of `backup.dir`, whatever the target is.
    backup_dir: std::path::PathBuf,
}

/// The entries of `show`, and the notes about the stream routes of the packages (`stream_notes`).
fn entries(common: &ConfigCommon, registry: &Registry, packages: &[Package]) -> anyhow::Result<(Vec<Entry>, String)> {
    // The keys of the installed packages, as a start adds them: `GET operator/settings` lists the same keys.
    let mut registry = registry.clone();
    for package in packages {
        let settings = package.manifest.config.keys().map(|key| PackageKey { key: key.clone(), secret: false });
        let secrets = package.manifest.secrets.keys().map(|key| PackageKey { key: key.clone(), secret: true });
        registry.add_package_keys(package.name.as_str(), &settings.chain(secrets).collect::<Vec<_>>())?;
    }
    let registry = &registry;
    let mut flags = Vec::new();
    flags.extend(common.public_url.clone().map(|url| ("http.publicUrl".to_string(), url)));
    let start = AuthStart { flags, env_file: common.env_file.clone(), config: common.config.clone(), ..AuthStart::default() };
    let mut layers = serve_settings::layers(&common.data, common.app.as_deref(), None, &start)?;
    serve_settings::check(&layers, registry)?;
    let auth = AuthSettings::load(&layers, registry).map_err(|error| anyhow::anyhow!(error.message))?;
    // The values that `serve` would use: a stored value that does not pass the checks of a start is not one of them.
    crate::stored_settings::fall_back_core(&mut layers, registry, &common.data, auth.public_url.host_str());
    // With no app there is no package to judge a stored row `pkg.*`.
    if !packages.is_empty() {
        crate::stored_settings::settle_packages(&mut layers, registry, &common.data, packages)?;
    }
    let notes = stream_notes(&layers, registry, packages)?;
    Ok((entries_of(&layers, registry, &common.data, auth, packages)?, notes))
}

/// One note for each JS package whose `routeMemoryMb` gives a `stream` call more places than the stream cap of these
/// settings at each loaded size: each call of its stream routes gets 503. `show` does not load the code, so it knows
/// neither the loaded size nor the stream routes. It checks the two ends: the loaded size 0 (the most places) and
/// `loadedMemoryMaxMb` (the fewest). The caps grow with the places, so a call that is refused at both ends (with a route
/// cap above 1 at both) is refused at each size between them. At 1 place a large call runs alone, so a server that can
/// have 1 place gets no note. The start writes a `warn` line at the real loaded size (`stream_routes_unservable`).
fn stream_notes(layers: &Layers, registry: &Registry, packages: &[Package]) -> anyhow::Result<String> {
    let pool = serve_settings::server_code_of(ServerCodeFlags::default(), layers, registry)?.pool();
    let (most, fewest) = (pool.places_at_loaded(0), pool.places_at_loaded(pool.runtime.loaded_memory_max_bytes));
    let mut notes = String::new();
    for package in packages.iter().filter(|package| package.rust().is_none()) {
        let Some(mb) = package.manifest.route_memory_mb else { continue };
        let memory = usize::try_from(mb).unwrap_or(usize::MAX).saturating_mul(1024 * 1024);
        let (high, low) = (pool.stream_fit(memory, most), pool.stream_fit(memory, fewest));
        if !high.servable() && !low.servable() {
            notes.push_str(&format!(
                "note: the stream routes of the package {} get 503 on this server: a call takes {} places (routeMemoryMb), and the stream cap is {} to {} (route cap {} to {}, {} to {} places, from loadedMemoryMaxMb to the loaded size 0)\n",
                printable_lines(package.name.as_str()),
                high.weight,
                low.stream_cap,
                high.stream_cap,
                low.route_cap,
                high.route_cap,
                low.places,
                high.places
            ));
        }
    }
    Ok(notes)
}

/// The entries of `layers`, which the caller has checked, with the settings of auth `auth` of those layers.
pub(crate) fn entries_of(
    layers: &Layers,
    registry: &Registry,
    data: &Path,
    auth: AuthSettings,
    packages: &[Package],
) -> anyhow::Result<Vec<Entry>> {
    entries_with(layers, registry, data, auth, packages, false)
}

/// [`entries_of`] for the answers of a running server, where a section that an operator may write can stop to resolve
/// (a directory or a deployment value changed). Such a section is no error: each of its keys has the value of its layer,
/// and `null` with the source `default` when no layer gives one.
pub(crate) fn entries_in_use(
    layers: &Layers,
    registry: &Registry,
    data: &Path,
    auth: AuthSettings,
    packages: &[Package],
) -> anyhow::Result<Vec<Entry>> {
    entries_with(layers, registry, data, auth, packages, true)
}

/// The settings of the section `prefix`. With `lenient`, a section that does not resolve gives its defaults, and its
/// prefix goes to `unresolved`.
fn section_or_default<T: Default>(
    resolved: anyhow::Result<T>,
    prefix: &'static str,
    lenient: bool,
    unresolved: &mut Vec<&'static str>,
) -> anyhow::Result<T> {
    match resolved {
        Err(_) if lenient => {
            unresolved.push(prefix);
            Ok(T::default())
        }
        resolved => resolved,
    }
}

fn entries_with(
    layers: &Layers,
    registry: &Registry,
    data: &Path,
    auth: AuthSettings,
    packages: &[Package],
    lenient: bool,
) -> anyhow::Result<Vec<Entry>> {
    let mut unresolved = Vec::new();
    let serve = serve_settings::resolve(&ServeGiven::default(), layers, registry)?;
    let code = serve_settings::server_code_of(ServerCodeFlags::default(), layers, registry)?;
    let files = FileSettings::resolve(layers, registry)?;
    let mail = section_or_default(MailSettings::resolve(layers, registry), "mail.", lenient, &mut unresolved)?;
    let push = PushSettings::resolve(layers, registry)?;
    let log = LogSettings::resolve(layers, registry)?;
    let backup = section_or_default(BackupSettings::resolve(layers, registry, data), "backup.", lenient, &mut unresolved)?;
    let tls = TlsSettings::resolve(layers, registry)?;
    let upgrades = section_or_default(UpgradeSettings::resolve(layers, registry), "upgrades.", lenient, &mut unresolved)?;
    let backup_dir = BackupSettings::default_dir(data);
    let pool = code.pool();
    let defaults = Defaults { serve, code, pool, auth, files, mail, push, log, backup, tls, upgrades, backup_dir };
    let mut entries: Vec<Entry> = registry.keys().map(|spec| entry(spec, layers, registry, &defaults, packages)).collect();
    // The defaults above stand in for a section that did not resolve: they are not its values.
    for entry in &mut entries {
        if let Entry::Value { key, value, source: Source::Default, .. } = entry
            && unresolved.iter().any(|prefix| key.starts_with(prefix))
        {
            *value = Value::Null;
        }
    }
    entries.extend(provider_secrets(layers, registry));
    Ok(entries)
}

fn entry(spec: KeyInfo<'_>, layers: &Layers, registry: &Registry, defaults: &Defaults, packages: &[Package]) -> Entry {
    let key = spec.key.to_string();
    if spec.place == Place::Secret {
        let source = layers.secret_source(registry, spec.key).map(|source| source.describe(spec.key));
        // The start takes an empty value as set, and it hides a stored secret.
        let empty = layers.env.get(&Registry::env_name(spec.key)).is_some_and(|(value, _)| value.is_empty());
        return Entry::Secret { key, source, empty, hidden: false, unread: false };
    }
    match layers.raw(registry, spec.key) {
        Some((raw, source)) => {
            let json_text = matches!(raw, Raw::Json(_));
            Entry::Value { key, value: raw_value(&raw, spec.repeat), json_text, derived: false, source }
        }
        None => {
            // A setting of a package has its default in the manifest of the package.
            let declared = crate::package_settings::declared_default(packages, spec.key);
            let (value, derived) = declared.map_or_else(|| default_of(spec.key, defaults), |value| (value, false));
            Entry::Value { key, value, json_text: false, derived, source: Source::Default }
        }
    }
}

/// The client secrets of the providers: the env names of the family, each with where it is set.
fn provider_secrets(layers: &Layers, registry: &Registry) -> Vec<Entry> {
    let names: BTreeSet<&str> = layers.env.names().map(|(name, _)| name).filter(|name| registry.is_family_env_name(name)).collect();
    names
        .into_iter()
        .map(|name| Entry::Secret {
            key: name.to_string(),
            source: layers.env.get(name).map(|(_, from)| Source::Env(name.to_string(), from).describe(name)),
            // The start takes an empty value as set, and it hides a stored secret.
            empty: layers.env.get(name).is_some_and(|(value, _)| value.is_empty()),
            hidden: false,
            unread: false,
        })
        .collect()
}

/// An integer or a boolean when the text is exactly one, else a string.
fn typed(text: &str) -> Value {
    if let Ok(number) = text.parse::<i64>()
        && number.to_string() == text
    {
        return json!(number);
    }
    if let Ok(number) = text.parse::<u64>()
        && number.to_string() == text
    {
        return json!(number);
    }
    match text {
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
        _ => Value::String(text.to_string()),
    }
}

fn strings(texts: &[String]) -> Value {
    Value::Array(texts.iter().map(|text| Value::String(text.clone())).collect())
}

fn raw_value(raw: &Raw, repeat: bool) -> Value {
    match raw {
        Raw::Texts(texts) if texts.len() == 1 && !repeat => typed(&texts[0]),
        Raw::Texts(texts) => strings(texts),
        Raw::Json(value) => value.clone(),
    }
}

fn millis(duration: std::time::Duration) -> Value {
    json!(u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
}

fn days(duration: std::time::Duration) -> Value {
    json!(duration.as_secs() / (24 * 3600))
}

/// The name of a level in the form of the key `log.sqliteLevel`.
fn level_name(level: tracing::level_filters::LevelFilter) -> &'static str {
    match level {
        tracing::level_filters::LevelFilter::OFF => "off",
        tracing::level_filters::LevelFilter::ERROR => "error",
        tracing::level_filters::LevelFilter::WARN => "warn",
        tracing::level_filters::LevelFilter::INFO => "info",
        tracing::level_filters::LevelFilter::DEBUG => "debug",
        _ => "trace",
    }
}

/// The value of a key that no layer gives, and whether the server derives it from other settings.
fn default_of(key: &str, defaults: &Defaults) -> (Value, bool) {
    let Defaults { serve, code, pool, auth, files, mail, push, log, backup, tls, upgrades, backup_dir } = defaults;
    let derived = |value: Value| (value, true);
    let plain = |value: Value| (value, false);
    match key {
        "http.port" => plain(json!(serve.port)),
        "http.sourceMaps" => plain(json!(serve.source_maps)),
        "http.allowOrigin" => plain(json!([])),
        "sync.maxConnections" => plain(json!(serve.max_connections)),
        "sync.maxConnectionsPerUser" => plain(json!(serve.max_connections_per_user)),
        "sync.maxClosingSockets" => plain(json!(serve.max_closing_sockets)),
        "retention.tombstoneDays" => plain(days(serve.retention.tombstones)),
        "retention.writeKeyDays" => plain(days(serve.retention.write_keys)),
        "storage.walCeilingMb" => plain(json!(serve.storage.wal_ceiling / (1024 * 1024))),
        "storage.readers" => plain(json!(serve.storage.readers.open)),
        "storage.maxIdleReaders" => plain(json!(serve.storage.readers.max_idle)),
        "rpc.maxInFlight" => plain(json!(serve.max_calls_in_flight)),
        "channels.maxSubscriptions" => plain(json!(serve.channels.max_subscriptions)),
        "channels.maxMessageBytes" => plain(json!(serve.channels.max_message_bytes)),
        "channels.publishPerSecond" => plain(json!(serve.channels.publish_per_second)),
        "channels.queueMessages" => plain(json!(serve.channels.queue_messages)),
        "convert.workers" => plain(json!(serve.convert.workers)),
        "convert.waitMs" => plain(millis(serve.convert.wait)),
        "convert.memoryMb" => plain(json!(serve.convert.memory_mb)),
        "convert.cpuMs" => plain(json!(serve.convert.cpu_ms)),
        "convert.timeoutMs" => plain(millis(serve.convert.timeout)),
        "convert.requireLandlock" => plain(json!(serve.convert.require_landlock)),
        "convert.backgroundWorkers" => plain(json!(serve.convert.background_workers)),
        "yjs.appendDelayMs" => plain(millis(serve.yjs.limits.append_delay)),
        "yjs.applyBudgetBytes" => plain(json!(serve.yjs.limits.apply_budget_bytes)),
        "yjs.awarenessBytes" => plain(json!(serve.yjs.limits.awareness_bytes)),
        "yjs.awarenessPerSecond" => plain(json!(serve.yjs.limits.awareness_per_second)),
        "yjs.batchMaxBytes" => plain(json!(serve.yjs.limits.batch_max_bytes)),
        "yjs.batchWindowMs" => plain(millis(serve.yjs.limits.batch_window)),
        "yjs.chunkBytes" => plain(json!(serve.yjs.limits.chunk_bytes)),
        "yjs.chunkWindow" => plain(json!(serve.yjs.limits.chunk_window)),
        "yjs.compactLogBytes" => plain(json!(serve.yjs.limits.compact_log_bytes)),
        "yjs.compactMaxRows" => plain(json!(serve.yjs.limits.compact_max_rows)),
        "yjs.compactRatio" => plain(json!(serve.yjs.limits.compact_ratio)),
        "yjs.maxDocumentsPerConnection" => plain(json!(serve.yjs.limits.max_documents_per_connection)),
        "yjs.maxOpenDocuments" => plain(json!(serve.yjs.limits.max_open_documents)),
        "yjs.maxStateBytes" => plain(json!(serve.yjs.limits.max_state_bytes)),
        "yjs.maxTransferBytes" => plain(json!(serve.yjs.limits.max_transfer_bytes)),
        "yjs.maxUpdateBytes" => plain(json!(serve.yjs.limits.max_update_bytes)),
        "yjs.parkAfterMs" => plain(millis(serve.yjs.limits.park_after)),
        "yjs.rateBurst" => plain(json!(serve.yjs.limits.rate_burst)),
        "yjs.ratePerSecond" => plain(json!(serve.yjs.limits.rate_per_second)),
        "yjs.reassemblyBytes" => plain(json!(serve.yjs.limits.reassembly_bytes)),
        "yjs.textDelayMs" => plain(millis(serve.yjs.limits.text_delay)),
        "yjs.transferIdleMs" => plain(millis(serve.yjs.limits.transfer_idle)),
        "shard.maxOrgs" => plain(json!(crate::shard_settings::DEFAULT_MAX_ORGS)),
        "shard.maxKeptRuntimes" => plain(json!(crate::shard_settings::DEFAULT_MAX_KEPT_RUNTIMES)),
        "shard.memoryMb" => plain(json!(crate::shard_settings::DEFAULT_MEMORY_MB)),
        "shard.org.writeRuntimes" => plain(json!(crate::shard_settings::OrgSizes::default().write_runtimes)),
        "shard.org.sharedThreads" => plain(json!(crate::shard_settings::OrgSizes::default().shared_threads)),
        "shard.org.runtimeMemoryMb" => plain(json!(crate::shard_settings::OrgSizes::default().runtime_memory_mb)),
        "shard.org.sharedCallMemoryMb" => plain(json!(crate::shard_settings::OrgSizes::default().shared_call_memory_mb)),
        "shard.org.sharedThreadMemoryMb" => plain(json!(crate::shard_settings::OrgSizes::default().shared_thread_memory_mb)),
        "shard.org.loadedMemoryMaxMb" => plain(json!(crate::shard_settings::OrgSizes::default().loaded_memory_max_mb)),
        "shard.org.readers" => plain(json!(crate::shard_settings::OrgSizes::default().readers)),
        "serverCode.writeRuntimes" => derived(json!(code.write_runtimes)),
        "serverCode.sharedThreads" => derived(json!(code.shared_threads)),
        "serverCode.serverSessions" => derived(json!(code.server_sessions)),
        "serverCode.afterHookConcurrency" => derived(json!(code.after_hook_concurrency)),
        "serverCode.jobConcurrency" => derived(json!(code.job_concurrency)),
        "serverCode.runtimeMemoryMb" => plain(json!(code.runtime_memory_mb)),
        "serverCode.sharedCallMemoryMb" => plain(json!(code.shared_call_memory_mb)),
        "serverCode.sharedThreadMemoryMb" => plain(json!(code.shared_thread_memory_mb)),
        // It follows `serverCode.sharedCallMemoryMb` and `serverCode.sharedThreadMemoryMb` (ruling 16 of user-sql-read).
        "serverCode.callMemoryMaxMb" => derived(json!(code.call_memory_max_mb)),
        "serverCode.loadedMemoryMaxMb" => plain(json!(code.loaded_memory_max_mb)),
        "serverCode.sharedTurnLimitMs" => plain(millis(code.shared_turn_limit)),
        "serverCode.sharedIdleRuntimes" => plain(json!(code.shared_idle_runtimes)),
        "serverCode.runtimeLoadLimitMs" => plain(millis(code.runtime_load_limit)),
        "serverCode.hookLimitMs" => plain(millis(code.hook_limit)),
        "serverCode.beforeCommitLimitMs" => plain(millis(code.before_commit_limit)),
        "serverCode.transactionHookLimitMs" => plain(millis(code.transaction_hook_limit)),
        // It follows `serverCode.transactionHookLimitMs` (ruling 5 of lane hook-limit-cpu).
        "serverCode.hookWallLimitMs" => derived(millis(code.hook_wall_limit)),
        "serverCode.guardLimitMs" => plain(millis(code.guard_limit)),
        "serverCode.callLimitMs" => plain(millis(code.call_limit)),
        // It follows `serverCode.callLimitMs` (ruling 16 of g88).
        "serverCode.callWallLimitMs" => derived(millis(code.call_wall_limit)),
        "serverCode.transactionLimitMs" => plain(millis(code.transaction_limit)),
        // It follows `serverCode.transactionLimitMs` above 3 s.
        "serverCode.transactionWallLimitMs" => derived(millis(code.transaction_wall_limit)),
        "serverCode.migrationStepLimitMs" => plain(millis(code.migration_step_limit)),
        "serverCode.readHoldMaxMs" => plain(millis(code.read_hold_max)),
        "routes.calls" => derived(json!(code.route_calls)),
        "routes.waitMs" => plain(millis(code.route_wait)),
        "routes.bodyLimitMb" => plain(json!(code.route_body_limit_mb)),
        "writes.maxChangeBytes" => plain(json!(code.max_change_bytes)),
        "writes.drainChunkRows" => plain(json!(code.drain_chunk_rows)),
        "routes.streamLimitMb" => plain(json!(code.route_stream_limit_mb)),
        "routes.streamLimitMs" => plain(millis(code.route_stream_limit)),
        // At most `routes.calls`.
        "routes.streamCalls" => derived(json!(code.route_stream_calls)),
        "routes.streamGraceMs" => plain(millis(code.route_stream_grace)),
        "routes.streamMinBytesPerSecond" => plain(json!(code.route_stream_min_rate)),
        "fetch.allowCidr" => plain(json!(code.fetch_allow_cidr.iter().map(ToString::to_string).collect::<Vec<_>>())),
        "fetch.calls" => plain(json!(code.fetch_calls)),
        "fetch.connections" => plain(json!(code.fetch_connections)),
        "serverCode.hookDepth" => plain(json!(code.hook_depth)),
        "serverCode.runtimeQueueLimit" => plain(json!(code.runtime_queue_limit)),
        "serverCode.runtimeQueueWaitMs" => plain(millis(code.runtime_queue_wait)),
        "serverCode.afterHookBacklog" => plain(json!(code.after_hook_backlog)),
        "serverCode.jobAttempts" => plain(json!(code.job_attempts)),
        "serverCode.jobRetryBaseMs" => plain(millis(code.job_retry_base)),
        "serverCode.jobRetryMaxMs" => plain(millis(code.job_retry_max)),
        "serverCode.failedJobRetentionDays" => plain(days(code.failed_job_retention)),
        "files.maxUploadMb" => plain(json!(files.max_upload_mb)),
        "files.urlMinutes" => plain(json!(files.url_minutes)),
        "files.unattachedHours" => plain(json!(files.unattached_hours)),
        "files.uploads" => plain(json!(files.uploads)),
        "files.uploadsPerUser" => plain(json!(files.uploads_per_user)),
        "files.store" => plain(json!("local")),
        "files.s3.region" => plain(json!("us-east-1")),
        "files.s3.prefix" => plain(json!("")),
        "files.s3.pathStyle" => plain(json!(false)),
        "files.s3.redirect" => plain(json!(true)),
        "files.s3.endpoint" | "files.s3.bucket" | "files.s3.accessKeyId" => plain(Value::Null),
        "mail.transport" => plain(json!(match mail.transport {
            MailTransport::Capture => "capture",
            MailTransport::Smtp => "smtp",
        })),
        "mail.from" => plain(json!(mail.from)),
        "mail.replyTo" => plain(json!(mail.reply_to)),
        "mail.maxRecipients" => plain(json!(mail.max_recipients)),
        "mail.maxAttachments" => plain(json!(mail.max_attachments)),
        "mail.maxAttachmentBytes" => plain(json!(mail.max_attachment_bytes)),
        "mail.maxMessageBytes" => plain(json!(mail.max_message_bytes)),
        "mail.smtp.host" => plain(json!(mail.host)),
        "mail.smtp.port" => derived(json!(mail.port)),
        "mail.smtp.security" => plain(json!(match mail.security {
            Security::StartTls => "starttls",
            Security::Tls => "tls",
            Security::None => "none",
        })),
        "packages.npmRegistry" => plain(json!(crate::npm_settings::DEFAULT_REGISTRY)),
        "packages.npmScopes" | "packages.gitHosts" => plain(json!([])),
        "packages.maxUnpackedMb" => plain(json!(crate::npm_settings::DEFAULT_MAX_UNPACKED_MB)),
        "mail.smtp.username" => plain(json!(mail.username)),
        "mail.smtp.timeoutSeconds" => plain(json!(mail.timeout_seconds)),
        "mail.smtp.pool" => plain(json!(mail.pool)),
        "mail.sendsPerMinute" => plain(json!(mail.sends_per_minute)),
        // Half of `mail.sendsPerMinute`, at least 1 (final fix M2).
        "mail.packageSendsPerMinute" => derived(json!(mail.package_limit())),
        "push.transport" => plain(json!(match push.transport {
            PushTransport::Capture => "capture",
            PushTransport::Send => "send",
        })),
        "push.sendsPerMinute" => plain(json!(push.sends_per_minute)),
        "push.apns.teamId" | "push.apns.keyId" | "push.apns.topic" => plain(Value::Null),
        "log.sqliteLevel" => plain(json!(level_name(log.sqlite_level))),
        "log.keepDays" => plain(json!(log.keep_days)),
        "audit.keepDays" => plain(json!(crate::audit_settings::DEFAULT_KEEP_DAYS)),
        "audit.maxPerRecord" => plain(json!(crate::audit_settings::DEFAULT_MAX_PER_RECORD)),
        "upgrades.auto" => plain(json!(if upgrades.auto { "on" } else { "off" })),
        "upgrades.window" => plain(json!(upgrades.window.to_string())),
        "upgrades.timeZone" => plain(json!(upgrades.zone.name())),
        "upgrades.resultJob" => plain(json!(upgrades.result_job.as_ref().map(|result| format!("{}.{}", result.package, result.job)))),
        "log.sentry.environment" => plain(json!(log.sentry_environment)),
        "log.sentry.sampleRate" => plain(json!(log.sentry_sample_rate)),
        "backup.schedule" => plain(json!(backup.schedule)),
        "backup.target" => plain(json!("local")),
        "backup.dir" => derived(json!(backup_dir.display().to_string())),
        "backup.keep" => plain(json!(backup.keep)),
        "backup.s3.region" => plain(json!("us-east-1")),
        "backup.s3.prefix" => plain(json!("")),
        "backup.s3.pathStyle" => plain(json!(false)),
        "backup.s3.endpoint" | "backup.s3.bucket" | "backup.s3.accessKeyId" => plain(Value::Null),
        "tls.mode" => plain(json!("off")),
        "tls.port" => plain(json!(tls.port)),
        "tls.bind" => plain(json!(tls.bind.iter().map(ToString::to_string).collect::<Vec<_>>())),
        "listeners.bind" => plain(json!(Vec::<String>::new())),
        "listeners.maxConnections" => plain(json!(code.listeners.max_connections)),
        "listeners.maxConnectionsPerAddress" => plain(json!(code.listeners.max_per_address)),
        "listeners.calls" => derived(json!(pool.listener_calls)),
        "listeners.waitMs" => plain(millis(code.listeners.wait)),
        "listeners.callLimitMs" => plain(millis(code.listeners.call_limit)),
        "listeners.frameMs" => plain(millis(code.listeners.frame)),
        "listeners.bufferMb" => plain(json!(code.listeners.buffer_mb)),
        "tls.domains" => derived(json!(tls.domains)),
        "tls.acme.directory" => plain(json!("letsencrypt")),
        "tls.acme.challenge" => plain(json!("tls-alpn-01")),
        "tls.httpPort" => plain(json!(crate::tls_settings::DEFAULT_HTTP_PORT)),
        "tls.acme.email" | "tls.certFile" | "tls.keyFile" => plain(Value::Null),
        "auth.firstRole" => derived(json!(auth.first_role)),
        "auth.issuerName" => derived(json!(auth.issuer_name)),
        _ => plain(auth_default(key)),
    }
}

/// The default text of a key of auth, as a list for a key of a list kind.
fn auth_default(key: &str) -> Value {
    let Some(setting) = AuthSettings::KEYS.iter().find(|setting| setting.key == key) else { return Value::Null };
    if matches!(setting.kind, SettingKind::Cidrs | SettingKind::Roles | SettingKind::RoleList) {
        let items: Vec<String> = setting.default.split(',').filter(|item| !item.is_empty()).map(str::to_string).collect();
        return strings(&items);
    }
    typed(setting.default)
}

/// A TOML basic string: the quote and the backslash escaped, and each character that a terminal could act on as `\u`.
fn toml_string(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c if c.is_control() || ferrobase_build::hides_text(c) || matches!(c, '\u{2028}' | '\u{2029}') => {
                out.push_str(&format!("\\u{:04X}", u32::from(c)));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The JSON text of `value`, with each character that a terminal could act on as `\u`. A JSON string accepts the escape;
/// the other characters of the text are ASCII.
fn json_text_of(value: &Value) -> String {
    let text = value.to_string();
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if ferrobase_build::hides_text(c) || matches!(c, '\u{2028}' | '\u{2029}') {
            out.push_str(&format!("\\u{:04X}", u32::from(c)));
        } else {
            out.push(c);
        }
    }
    out
}

fn toml_value(value: &Value) -> String {
    match value {
        Value::String(text) => toml_string(text),
        Value::Array(items) => format!("[{}]", items.iter().map(toml_value).collect::<Vec<_>>().join(", ")),
        other => other.to_string(),
    }
}

fn line(entry: &Entry) -> String {
    match entry {
        Entry::Value { key, value, json_text, derived, source } => {
            let text = if *json_text { json_text_of(value) } else { toml_value(value) };
            let shown = if *derived { format!("<derived: {text}>") } else { text };
            format!("{key} = {shown}  # {}", printable_lines(&source.describe(key)))
        }
        Entry::Secret { key, source: Some(source), empty, hidden, .. } => {
            let note = if *hidden { " (the stored value is hidden)" } else { "" };
            format!("{}: secret{}  # {}{note}", printable_lines(key), if *empty { " (empty)" } else { "" }, printable_lines(source))
        }
        Entry::Secret { key, unread: true, .. } => {
            format!("{}: unknown  # the stored secrets could not be read", printable_lines(key))
        }
        Entry::Secret { key, source: None, .. } => format!("{}: not set", printable_lines(key)),
    }
}

fn json_entry(entry: &Entry) -> Value {
    match entry {
        Entry::Value { key, value, derived, source, .. } => {
            let mut object = json!({"key": key, "value": value, "source": source.describe(key)});
            if *derived {
                object["derived"] = Value::Bool(true);
            }
            object
        }
        Entry::Secret { key, source, empty, hidden, unread } => {
            let mut object = json!({"key": key, "secret": true, "source": source});
            for (name, set) in [("empty", empty), ("hidden", hidden), ("unread", unread)] {
                if *set {
                    object[name] = Value::Bool(true);
                }
            }
            object
        }
    }
}

fn render(entries: &[Entry], json: bool) -> String {
    if json {
        return json_line(&json!({"keys": entries.iter().map(json_entry).collect::<Vec<_>>()}));
    }
    entries.iter().map(|entry| line(entry) + "\n").collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set_command() -> SecretCommand {
        let common = ConfigCommon { data: PathBuf::from("."), json: false, app: None, public_url: None, env_file: None, config: None };
        SecretCommand::Set { common, key: "pkg.fbtest.token".to_string(), value_stdin: true, value_file: None }
    }

    #[test]
    fn a_set_that_needs_a_restart_says_so() {
        let needed = secret_text(&set_command(), &json!({"key": "pkg.fbtest.token", "restartNeeded": true}));
        assert_eq!(needed, "stored the secret pkg.fbtest.token; restart the server to apply it\n");
        let twin = secret_text(&set_command(), &json!({"key": "pkg.fbtest.token", "restartNeeded": false}));
        assert_eq!(twin, "stored the secret pkg.fbtest.token\n");
    }
}
