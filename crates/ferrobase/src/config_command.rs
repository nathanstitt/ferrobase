//! `ferrobase config`: show the settings of a start with the source of each value.
//!
//! `show` changes nothing on disk (spec ruling 38): it makes no data directory and no key file, and opens no database.
//! It reads the layers as `serve` does, checks them, and prints each key of the registry with its value and its source.
//! A secret is named with its source and its text is never read here.
use std::{collections::BTreeSet, path::PathBuf};

use ferrobase_auth::settings::{AuthSettings, SettingKind};
use ferrobase_config::{KeySpec, Layers, Place, Raw, Registry, Source};
use serde_json::{Value, json};

use crate::{
    AuthStart, ServerCodeFlags, ServerCodeSettings,
    build_command::{json_line, printable_lines},
    migrate::Outcome,
    serve_settings::{self, ServeGiven, ServeValues},
};

/// The subcommands of `ferrobase config`.
#[derive(Debug, Clone, clap::Subcommand)]
pub enum ConfigCommand {
    /// Print each key with its value and the source of the value, in key order: `<key> = <value>  # <source>`. A value
    /// that the server derives from other settings is `<derived: value>`. A secret is `<key>: secret  # <source>`, or
    /// `<key>: not set`; its text is never printed. Nothing is made or changed on disk. Exit 0: done. Exit 1: `error:`
    /// on stderr. With --json stdout holds `{"keys": [{key, value, source}]}`, or `{"ok": false, "error": {code,
    /// message}}`.
    Show {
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
    /// The .env file; the default is <data>/.env when it exists.
    #[arg(long, value_name = "PATH")]
    pub env_file: Option<PathBuf>,
    /// The configuration file; the default is <data>/ferrobase.toml when it exists.
    #[arg(long, value_name = "PATH")]
    pub config: Option<PathBuf>,
}

/// One line of the output.
enum Entry {
    /// A key with a value.
    Value {
        key: String,
        value: Value,
        /// The value of `package.json`: the line shows its JSON text, not TOML.
        json_text: bool,
        /// The server derives the value from other settings (no layer gave one).
        derived: bool,
        source: String,
    },
    /// A secret: its source, or none when it is not set.
    Secret { key: String, source: Option<String> },
}

/// Runs a `config` command. A failure is the outcome with exit code 1, so that `--json` has its own shape.
///
/// # Errors
/// None: each failure of a load is in the outcome.
pub async fn run(command: ConfigCommand, registry: Registry) -> anyhow::Result<Outcome> {
    let ConfigCommand::Show { common } = command;
    Ok(match entries(&common, &registry) {
        Ok(entries) => Outcome { code: 0, stdout: render(&entries, common.json), stderr: String::new() },
        Err(error) => failure(&error, common.json),
    })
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
    auth: AuthSettings,
}

fn entries(common: &ConfigCommon, registry: &Registry) -> anyhow::Result<Vec<Entry>> {
    let mut flags = Vec::new();
    flags.extend(common.public_url.clone().map(|url| ("http.publicUrl".to_string(), url)));
    let start = AuthStart { flags, env_file: common.env_file.clone(), config: common.config.clone(), ..AuthStart::default() };
    let layers = serve_settings::layers(&common.data, common.app.as_deref(), None, &start)?;
    serve_settings::check(&layers, registry)?;
    let auth = AuthSettings::load(&layers, registry).map_err(|error| anyhow::anyhow!(error.message))?;
    let serve = serve_settings::resolve(&ServeGiven::default(), &layers, registry)?;
    let mut flags = ServerCodeFlags::default();
    let filled = flags.fill_from(&layers, registry)?;
    let code = flags.settings_with_sources(&filled)?;
    let defaults = Defaults { serve, code, auth };
    let mut entries: Vec<Entry> = registry.keys().map(|spec| entry(spec, &layers, registry, &defaults)).collect();
    entries.extend(provider_secrets(&layers, registry));
    Ok(entries)
}

fn entry(spec: KeySpec, layers: &Layers, registry: &Registry, defaults: &Defaults) -> Entry {
    let key = spec.key.to_string();
    if spec.place == Place::Secret {
        return Entry::Secret { key, source: layers.secret_source(registry, spec.key).map(|source| source.describe(spec.key)) };
    }
    match layers.raw(registry, spec.key) {
        Some((raw, source)) => {
            let json_text = matches!(raw, Raw::Json(_));
            Entry::Value { key, value: raw_value(&raw, spec.repeat), json_text, derived: false, source: source.describe(spec.key) }
        }
        None => {
            let (value, derived) = default_of(spec.key, defaults);
            Entry::Value { key, value, json_text: false, derived, source: Source::Default.describe(spec.key) }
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

/// The value of a key that no layer gives, and whether the server derives it from other settings.
fn default_of(key: &str, defaults: &Defaults) -> (Value, bool) {
    let Defaults { serve, code, auth } = defaults;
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
        "serverCode.writeRuntimes" => derived(json!(code.write_runtimes)),
        "serverCode.sharedThreads" => derived(json!(code.shared_threads)),
        "serverCode.serverSessions" => derived(json!(code.server_sessions)),
        "serverCode.afterHookConcurrency" => derived(json!(code.after_hook_concurrency)),
        "serverCode.jobConcurrency" => derived(json!(code.job_concurrency)),
        "serverCode.runtimeMemoryMb" => plain(json!(code.runtime_memory_mb)),
        "serverCode.sharedCallMemoryMb" => plain(json!(code.shared_call_memory_mb)),
        "serverCode.sharedThreadMemoryMb" => plain(json!(code.shared_thread_memory_mb)),
        "serverCode.sharedTurnLimitMs" => plain(millis(code.shared_turn_limit)),
        "serverCode.sharedIdleRuntimes" => plain(json!(code.shared_idle_runtimes)),
        "serverCode.runtimeLoadLimitMs" => plain(millis(code.runtime_load_limit)),
        "serverCode.hookLimitMs" => plain(millis(code.hook_limit)),
        "serverCode.beforeCommitLimitMs" => plain(millis(code.before_commit_limit)),
        "serverCode.transactionHookLimitMs" => plain(millis(code.transaction_hook_limit)),
        "serverCode.guardLimitMs" => plain(millis(code.guard_limit)),
        "serverCode.callLimitMs" => plain(millis(code.call_limit)),
        "serverCode.transactionLimitMs" => plain(millis(code.transaction_limit)),
        "serverCode.hookDepth" => plain(json!(code.hook_depth)),
        "serverCode.runtimeQueueLimit" => plain(json!(code.runtime_queue_limit)),
        "serverCode.runtimeQueueWaitMs" => plain(millis(code.runtime_queue_wait)),
        "serverCode.afterHookBacklog" => plain(json!(code.after_hook_backlog)),
        "serverCode.jobAttempts" => plain(json!(code.job_attempts)),
        "serverCode.jobRetryBaseMs" => plain(millis(code.job_retry_base)),
        "serverCode.jobRetryMaxMs" => plain(millis(code.job_retry_max)),
        "serverCode.failedJobRetentionDays" => plain(days(code.failed_job_retention)),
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
            let text = if *json_text { value.to_string() } else { toml_value(value) };
            let shown = if *derived { format!("<derived: {text}>") } else { text };
            format!("{key} = {shown}  # {}", printable_lines(source))
        }
        Entry::Secret { key, source: Some(source) } => format!("{key}: secret  # {}", printable_lines(source)),
        Entry::Secret { key, source: None } => format!("{key}: not set"),
    }
}

fn json_entry(entry: &Entry) -> Value {
    match entry {
        Entry::Value { key, value, derived, source, .. } => {
            let mut object = json!({"key": key, "value": value, "source": source});
            if *derived {
                object["derived"] = Value::Bool(true);
            }
            object
        }
        Entry::Secret { key, source } => json!({"key": key, "secret": true, "source": source}),
    }
}

fn render(entries: &[Entry], json: bool) -> String {
    if json {
        return json_line(&json!({"keys": entries.iter().map(json_entry).collect::<Vec<_>>()}));
    }
    entries.iter().map(|entry| line(entry) + "\n").collect()
}
