//! `ferrobase auth` (spec 26): the commands that change users, sessions, keys and org settings. Each one builds one
//! request of the control socket. A running server gets it through `<data>/control.sock`; with no server the command
//! takes the lock of the data directory, opens the database itself and runs the same `dispatch` with the actor `cli`
//! (spec 26.1). With the lock held and no socket it writes nothing and fails with `server_unreachable`.
//!
//! A secret (a password, a hash) comes from stdin, never from an argument. The exit code is 0 for success and 1 for an
//! error; with `--json` stdout has the JSON line of the socket, also for an error.
//!
//! The direct path opens `Auth`, which starts its timers on the tokio runtime of the command (`main` runs each command
//! in one). They stop when `Auth` is dropped at the end of the command.
use std::{
    io::Read as _,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::Context as _;
use clap::{ArgGroup, Args, Subcommand};
use ferrobase_auth::{
    Actor, Auth, AuthParts, UserChanges,
    config_secrets::MAX_SECRET_BYTES,
    control::{self, ControlRequest, Reach},
    mail::CaptureMailer,
    secrets::{EnvValues, MasterKey},
    settings::AuthSettings,
};
use ferrobase_config::Registry;
use ferrobase_data::{Database, Options, PackageName, Schema};
use ferrobase_sync::{auth::NoSockets, time::SystemTimer};
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::{AuthStart, core_package, migrate::Outcome};

/// The arguments of each `auth` command.
#[derive(Debug, Clone, Args)]
pub struct Common {
    /// The data directory of the server.
    #[arg(long)]
    pub data: PathBuf,
    /// Print one JSON line: the answer of the control socket, also for an error.
    #[arg(long)]
    pub json: bool,
    /// With no server: the app directory, whose package.json gives settings (roles, password rules). Not read through
    /// the socket.
    #[arg(long, value_name = "DIR")]
    pub app: Option<PathBuf>,
    /// With no server: the public URL of the server (as `serve --public-url`), for the tokens of `auth token`. Also
    /// FERROBASE_HTTP_PUBLIC_URL.
    #[arg(long, value_name = "URL")]
    pub public_url: Option<String>,
    /// With no server: the .env file of the settings; the default is `<data>/.env` when it exists.
    // `help` keeps the backticks of rustdoc out of `--help`; so below.
    #[arg(long, value_name = "PATH", help = "With no server: the .env file of the settings; the default is <data>/.env when it exists")]
    pub env_file: Option<PathBuf>,
    /// With no server: the configuration file (TOML) of the settings; the default is `<data>/ferrobase.toml` when it
    /// exists.
    #[arg(
        long,
        value_name = "PATH",
        help = "With no server: the configuration file (TOML) of the settings; the default is <data>/ferrobase.toml when it exists"
    )]
    pub config: Option<PathBuf>,
}

/// The commands of `ferrobase auth`.
#[derive(Debug, Subcommand)]
pub enum AuthCommand {
    /// Make a user. A user with this email and the same values is success; other values are an error with no change.
    #[command(group(ArgGroup::new("secret").required(true).args(["password_stdin", "password_hash_stdin", "invite"])))]
    CreateUser {
        /// The data directory and the output.
        #[command(flatten)]
        common: Common,
        /// The email.
        #[arg(long)]
        email: String,
        /// The role.
        #[arg(long)]
        role: String,
        /// The id of the user (a ULID); a new one when absent.
        #[arg(long)]
        id: Option<String>,
        /// The shown name.
        #[arg(long)]
        name: Option<String>,
        /// The username.
        #[arg(long)]
        username: Option<String>,
        /// Make a superuser.
        #[arg(long)]
        superuser: bool,
        /// Read the password from stdin.
        #[arg(long)]
        password_stdin: bool,
        /// Read an Argon2id PHC text from stdin.
        #[arg(long)]
        password_hash_stdin: bool,
        /// Make an invite in place of a password: print an invite token (and its link).
        #[arg(long)]
        invite: bool,
    },
    /// Set the password (read from stdin) and end the user's sessions.
    SetPassword {
        /// The data directory and the output.
        #[command(flatten)]
        common: Common,
        /// An id or an email.
        /// An id or an email.
        #[arg(long)]
        user: String,
        /// Read the password from stdin.
        #[arg(long, required = true)]
        password_stdin: bool,
    },
    /// Set the role of a user. The sessions stay.
    SetRole {
        /// The data directory and the output.
        #[command(flatten)]
        common: Common,
        /// An id or an email.
        #[arg(long)]
        user: String,
        /// The role.
        #[arg(long)]
        role: String,
    },
    /// Give or take the superuser flag.
    #[command(group(ArgGroup::new("flag").required(true).args(["on", "off"])))]
    SetSuperuser {
        /// The data directory and the output.
        #[command(flatten)]
        common: Common,
        /// An id or an email.
        #[arg(long)]
        user: String,
        /// Give the flag.
        #[arg(long)]
        on: bool,
        /// Take the flag.
        #[arg(long)]
        off: bool,
    },
    /// Set or clear the demo marker of a user: the one package whose route can start a session of the user with no proof.
    #[command(group(ArgGroup::new("marker").required(true).args(["package", "clear"])))]
    SetDemo {
        /// The data directory and the output.
        #[command(flatten)]
        common: Common,
        /// An id or an email.
        #[arg(long)]
        user: String,
        /// The package name.
        #[arg(long)]
        package: Option<String>,
        /// Clear the marker.
        #[arg(long)]
        clear: bool,
    },
    /// Disable a user: each session ends.
    Disable {
        /// The data directory and the output.
        #[command(flatten)]
        common: Common,
        /// An id or an email.
        #[arg(long)]
        user: String,
    },
    /// Enable a user.
    Enable {
        /// The data directory and the output.
        #[command(flatten)]
        common: Common,
        /// An id or an email.
        #[arg(long)]
        user: String,
    },
    /// Delete a user. The server must run: the delete runs the offboard of the packages.
    DeleteUser {
        /// The data directory and the output.
        #[command(flatten)]
        common: Common,
        /// An id or an email.
        #[arg(long)]
        user: String,
        /// The new owner of the user's rows (an id or an email). Without it the rows stay with the deleted user.
        #[arg(long)]
        transfer_to: Option<String>,
        /// The options for the offboard of the packages: one JSON object of at most 4096 bytes.
        #[arg(long)]
        options: Option<String>,
        /// Run all of the delete and roll it back: the answer has the counts, and nothing changes.
        #[arg(long)]
        dry_run: bool,
    },
    /// End each session of a user.
    EndSessions {
        /// The data directory and the output.
        #[command(flatten)]
        common: Common,
        /// An id or an email.
        #[arg(long)]
        user: String,
    },
    /// Delete the TOTP enrolment and the recovery codes of a user, also of a superuser, and end its sessions.
    ResetMfa {
        /// The data directory and the output.
        #[command(flatten)]
        common: Common,
        /// An id or an email.
        #[arg(long)]
        user: String,
    },
    /// Make a session with the method `cli` and print its access token (and its refresh token with --refresh).
    Token {
        /// The data directory and the output.
        #[command(flatten)]
        common: Common,
        /// An id or an email.
        #[arg(long)]
        user: String,
        /// Also print a refresh token.
        #[arg(long)]
        refresh: bool,
    },
    /// Add a signing key; the old key verifies for 60 minutes more.
    RotateKey {
        /// The data directory and the output.
        #[command(flatten)]
        common: Common,
    },
    /// Make a new master key: each wrapped value is sealed again, each app password is deleted (each device needs a new
    /// one), and the key file is written (spec 10).
    RotateMasterKey {
        /// The data directory and the output.
        #[command(flatten)]
        common: Common,
        /// The new key goes to FERROBASE_SECRET_KEY, not to the key file: the command makes it and writes it to
        /// --key-out first. Set FERROBASE_SECRET_KEY to it (or give that file as --env-file) before the next start.
        #[arg(long)]
        to_env: bool,
        /// With --to-env: a new file (mode 0600) for the line `FERROBASE_SECRET_KEY=<key>`, written before the rotation.
        #[arg(long, help = "With --to-env: a new file (mode 0600) for the line FERROBASE_SECRET_KEY=<key>, written before the rotation")]
        key_out: Option<PathBuf>,
    },
    /// For a lost master key, with no server: a new master key and signing key; each TOTP enrolment, recovery code,
    /// provider secret and app password, and the TLS certificates and the ACME account, are deleted, and each session
    /// ends.
    ResetSecrets {
        /// The data directory and the output.
        #[command(flatten)]
        common: Common,
        /// Confirm the deletes.
        #[arg(long)]
        yes: bool,
    },
    /// Set, remove or list the sign-in providers (spec 20.1).
    Provider {
        /// Set, remove or list.
        #[command(subcommand)]
        command: ProviderCommand,
    },
    /// List or revoke the app passwords of a user.
    AppPassword {
        /// List or revoke.
        #[command(subcommand)]
        command: AppPasswordCommand,
    },
    /// Make, list or revoke the API tokens of a user, with no app screen.
    ApiToken {
        /// Create, list or revoke.
        #[command(subcommand)]
        command: ApiTokenCommand,
    },
    /// Read or change the org settings.
    Settings {
        /// Get or set.
        #[command(subcommand)]
        command: SettingsCommand,
    },
    /// Read the audit events, newest first.
    Events {
        /// The data directory and the output.
        #[command(flatten)]
        common: Common,
        /// An id or an email.
        #[arg(long)]
        user: Option<String>,
        /// An event name, such as user.disabled.
        #[arg(long)]
        event: Option<String>,
        /// The earliest time, in milliseconds since 1970.
        #[arg(long, value_name = "MILLISECONDS")]
        since: Option<i64>,
        /// The most events (1 to 1000).
        #[arg(long)]
        limit: Option<u32>,
    },
}

/// The commands of `ferrobase auth settings`.
#[derive(Debug, Subcommand)]
pub enum SettingsCommand {
    /// Print the org settings.
    Get {
        /// The data directory and the output.
        #[command(flatten)]
        common: Common,
    },
    /// Change one org setting, such as `requireMfa true`.
    Set {
        /// The data directory and the output.
        #[command(flatten)]
        common: Common,
        /// The key of the setting.
        key: String,
        /// A JSON value (true, false, a number) or a text.
        value: String,
    },
}

/// The commands of `ferrobase auth app-password`.
#[derive(Debug, Subcommand)]
pub enum AppPasswordCommand {
    /// Print the app passwords of a user, oldest first, with no secret.
    List {
        /// The data directory and the output.
        #[command(flatten)]
        common: Common,
        /// An id or an email.
        #[arg(long)]
        user: String,
    },
    /// Delete one app password of a user (--id) or each one (--all). The device that used it is refused at once.
    #[command(group(ArgGroup::new("which").required(true).args(["id", "all"])))]
    Revoke {
        /// The data directory and the output.
        #[command(flatten)]
        common: Common,
        /// An id or an email.
        #[arg(long)]
        user: String,
        /// The id of the app password.
        #[arg(long)]
        id: Option<String>,
        /// Each app password of the user.
        #[arg(long)]
        all: bool,
    },
}

/// The commands of `ferrobase auth api-token`.
#[derive(Debug, Subcommand)]
pub enum ApiTokenCommand {
    /// Make an API token of a user and print its text one time. The token ends after --expires-in-days (1 to 180).
    /// Only a superuser gets the scope admin.
    Create {
        /// The data directory and the output.
        #[command(flatten)]
        common: Common,
        /// An id or an email.
        #[arg(long)]
        user: String,
        /// A scope: read, write or admin. Give the flag one time for each scope.
        #[arg(long = "scope", value_name = "SCOPE", required = true)]
        scopes: Vec<String>,
        /// The days until the token ends: 1 to 180.
        #[arg(long, value_name = "DAYS", required = true)]
        expires_in_days: u32,
        /// The name of the token. The default is "ferrobase auth api-token create".
        #[arg(long)]
        name: Option<String>,
    },
    /// Print the live API tokens of a user, oldest first, with no secret.
    List {
        /// The data directory and the output.
        #[command(flatten)]
        common: Common,
        /// An id or an email.
        #[arg(long)]
        user: String,
    },
    /// Revoke one API token of a user (--id) or each one (--all). A client that uses it is refused at once.
    #[command(group(ArgGroup::new("which").required(true).args(["id", "all"])))]
    Revoke {
        /// The data directory and the output.
        #[command(flatten)]
        common: Common,
        /// An id or an email.
        #[arg(long)]
        user: String,
        /// The id of the API token.
        #[arg(long)]
        id: Option<String>,
        /// Each API token of the user.
        #[arg(long)]
        all: bool,
    },
}

/// The commands of `ferrobase auth provider`.
#[derive(Debug, Subcommand)]
pub enum ProviderCommand {
    /// Make or change a provider. For `oidc` the server reads the discovery document of the issuer first. The client
    /// secret comes from stdin or a file, never from an argument; `FERROBASE_AUTH_PROVIDER_<ID>_CLIENT_SECRET` of the
    /// server's environment wins over it.
    #[command(
        group(ArgGroup::new("secret").required(true).args(["client_secret_stdin", "client_secret_file"])),
        about = "Make or change a provider. For `oidc` the server reads the discovery document of the issuer first. The client secret comes from stdin or a file, never from an argument; FERROBASE_AUTH_PROVIDER_<ID>_CLIENT_SECRET of the server's environment wins over it"
    )]
    Set {
        /// The data directory and the output.
        #[command(flatten)]
        common: Common,
        /// The provider id: a-z, then a-z, 0-9 and '_', at most 32 characters.
        id: String,
        /// `oidc` or `github`.
        #[arg(long)]
        kind: String,
        /// The issuer URL (oidc), such as <https://accounts.google.com>.
        #[arg(long, help = "The issuer URL (oidc), such as https://accounts.google.com")]
        issuer: Option<String>,
        /// The client id at the provider.
        #[arg(long)]
        client_id: String,
        /// Read the client secret from stdin.
        #[arg(long)]
        client_secret_stdin: bool,
        /// Read the client secret from this file.
        #[arg(long, value_name = "PATH")]
        client_secret_file: Option<PathBuf>,
        /// The shown name.
        #[arg(long)]
        name: Option<String>,
        /// The scopes, separated by spaces.
        #[arg(long)]
        scopes: Option<String>,
        /// Users can sign in with the provider. With neither --enabled nor --disabled, a new provider is enabled and a
        /// stored one keeps its state.
        #[arg(long, conflicts_with = "disabled")]
        enabled: bool,
        /// Users cannot sign in with the provider.
        #[arg(long)]
        disabled: bool,
        /// Disable the provider or change its issuer also when it is the only sign-in method of a user. Such a user
        /// keeps the account, the user's sessions end, and the user gets a password by the mail password reset.
        #[arg(long)]
        force: bool,
    },
    /// Delete a provider and the links of users to it. It is refused when the provider is the only sign-in method of a
    /// user, unless --force.
    Remove {
        /// The data directory and the output.
        #[command(flatten)]
        common: Common,
        /// The provider id.
        id: String,
        /// Remove the provider also when it is the only sign-in method of a user. Such a user keeps the account and
        /// gets a password by the mail password reset.
        #[arg(long)]
        force: bool,
    },
    /// Print the providers, with no secret.
    List {
        /// The data directory and the output.
        #[command(flatten)]
        common: Common,
    },
}

impl AuthCommand {
    /// True when the command prints one JSON line.
    #[must_use]
    pub fn json(&self) -> bool {
        self.common().json
    }

    fn common(&self) -> &Common {
        match self {
            AuthCommand::CreateUser { common, .. }
            | AuthCommand::SetPassword { common, .. }
            | AuthCommand::SetRole { common, .. }
            | AuthCommand::SetSuperuser { common, .. }
            | AuthCommand::SetDemo { common, .. }
            | AuthCommand::Disable { common, .. }
            | AuthCommand::Enable { common, .. }
            | AuthCommand::DeleteUser { common, .. }
            | AuthCommand::EndSessions { common, .. }
            | AuthCommand::ResetMfa { common, .. }
            | AuthCommand::Token { common, .. }
            | AuthCommand::RotateKey { common }
            | AuthCommand::RotateMasterKey { common, .. }
            | AuthCommand::ResetSecrets { common, .. }
            | AuthCommand::Events { common, .. }
            | AuthCommand::AppPassword { command: AppPasswordCommand::List { common, .. } | AppPasswordCommand::Revoke { common, .. } }
            | AuthCommand::ApiToken {
                command:
                    ApiTokenCommand::Create { common, .. } | ApiTokenCommand::List { common, .. } | ApiTokenCommand::Revoke { common, .. },
            }
            | AuthCommand::Settings { command: SettingsCommand::Get { common } | SettingsCommand::Set { common, .. } }
            | AuthCommand::Provider {
                command: ProviderCommand::Set { common, .. } | ProviderCommand::Remove { common, .. } | ProviderCommand::List { common },
            } => common,
        }
    }
}

/// The secret on stdin: all of it, without one line end at the end.
pub(crate) fn read_stdin(what: &str) -> anyhow::Result<Zeroizing<String>> {
    read_bounded(std::io::stdin(), what, "stdin")
}

/// The secret in the file `path`: all of it, without one line end at the end. The error names the path, never the text.
/// A link or a FIFO is read as any file is (`--value-file <(pass show x)` gives one).
pub(crate) fn read_secret_file(path: &Path, what: &str) -> anyhow::Result<Zeroizing<String>> {
    let file = std::fs::File::open(path).with_context(|| format!("cannot read the {what} {}", path.display()))?;
    read_bounded(file, what, &path.display().to_string())
}

/// At most [`MAX_SECRET_BYTES`] bytes and a line end of `reader`, into a buffer of its final size (no growth that leaves
/// a copy of the text behind), as text with one line end removed. A longer input is refused, so a wrong file (or
/// `/dev/zero`) cannot grow the memory of the process. The error names `from`, never the text.
fn read_bounded(reader: impl std::io::Read, what: &str, from: &str) -> anyhow::Result<Zeroizing<String>> {
    const LINE_END: usize = 2;
    let limit = MAX_SECRET_BYTES + LINE_END;
    let mut bytes = Zeroizing::new(Vec::with_capacity(limit + 1));
    reader.take(limit as u64 + 1).read_to_end(&mut bytes).with_context(|| format!("cannot read the {what} from {from}"))?;
    if bytes.len() > limit {
        anyhow::bail!("the {what} from {from} is longer than {MAX_SECRET_BYTES} bytes");
    }
    let end = match bytes.as_slice() {
        [.., b'\r', b'\n'] => bytes.len() - 2,
        [.., b'\n'] => bytes.len() - 1,
        _ => bytes.len(),
    };
    bytes.truncate(end);
    let text = std::str::from_utf8(&bytes).with_context(|| format!("the {what} from {from} is not UTF-8 text"))?;
    Ok(Zeroizing::new(text.to_string()))
}

/// The request of a `provider` command, with the client secret of stdin or the file.
fn provider_request(command: &ProviderCommand) -> anyhow::Result<(String, Value)> {
    match command {
        ProviderCommand::Set {
            id,
            kind,
            issuer,
            client_id,
            client_secret_stdin,
            client_secret_file,
            name,
            scopes,
            enabled,
            disabled,
            force,
            ..
        } => {
            let secret = match (client_secret_stdin, client_secret_file) {
                (true, _) => read_stdin("client secret")?,
                (false, Some(path)) => read_secret_file(path, "client secret file")?,
                (false, None) => return Err(anyhow::anyhow!("give --client-secret-stdin or --client-secret-file")),
            };
            let mut args = json!({"id": id, "kind": kind, "clientId": client_id, "clientSecret": secret.as_str()});
            for (key, value) in [("issuer", issuer), ("name", name), ("scopes", scopes)] {
                if let Some(value) = value {
                    args[key] = Value::from(value.as_str());
                }
            }
            if *enabled || *disabled {
                args["enabled"] = Value::Bool(*enabled);
            }
            if *force {
                args["force"] = Value::Bool(true);
            }
            Ok(("provider.set".into(), args))
        }
        ProviderCommand::Remove { id, force, .. } => Ok(("provider.remove".into(), json!({"id": id, "force": force}))),
        ProviderCommand::List { .. } => Ok(("provider.list".into(), json!({}))),
    }
}

/// The op and the arguments of `command`, with the secrets of stdin.
fn request(command: &AuthCommand) -> anyhow::Result<(String, Value)> {
    let user_op = |op: &str, user: &str| Ok((op.to_string(), json!({"user": user})));
    match command {
        AuthCommand::CreateUser { email, role, id, name, username, superuser, password_stdin, password_hash_stdin, invite, .. } => {
            let mut args = json!({"email": email, "role": role, "superuser": superuser});
            for (key, value) in [("id", id), ("name", name), ("username", username)] {
                if let Some(value) = value {
                    args[key] = Value::from(value.as_str());
                }
            }
            if *password_stdin {
                args["password"] = Value::from(read_stdin("password")?.as_str());
            } else if *password_hash_stdin {
                args["passwordHash"] = Value::from(read_stdin("password hash")?.as_str());
            } else if *invite {
                args["invite"] = Value::Bool(true);
            }
            Ok(("user.create".into(), args))
        }
        AuthCommand::SetPassword { user, .. } => {
            Ok(("user.set_password".into(), json!({"user": user, "password": read_stdin("password")?.as_str()})))
        }
        AuthCommand::SetRole { user, role, .. } => Ok(("user.set_role".into(), json!({"user": user, "role": role}))),
        AuthCommand::SetSuperuser { user, on, .. } => Ok(("user.set_superuser".into(), json!({"user": user, "on": on}))),
        // `--clear` sends no package: the op clears the marker. Clap takes exactly one of the two flags.
        AuthCommand::SetDemo { user, package, .. } => Ok(("user.set_demo".into(), json!({"user": user, "package": package}))),
        AuthCommand::Disable { user, .. } => user_op("user.disable", user),
        AuthCommand::Enable { user, .. } => user_op("user.enable", user),
        AuthCommand::DeleteUser { user, transfer_to, options, dry_run, .. } => {
            let mut args = json!({"user": user});
            if let Some(to) = transfer_to {
                args["transfer_to"] = Value::from(to.as_str());
            }
            if let Some(options) = options {
                // The op checks that it is an object and its size.
                args["options"] = ferrobase_json::from_str(options).context("--options must be JSON")?;
            }
            if *dry_run {
                args["dry_run"] = Value::Bool(true);
            }
            Ok(("user.delete".into(), args))
        }
        AuthCommand::EndSessions { user, .. } => user_op("user.end_sessions", user),
        AuthCommand::ResetMfa { user, .. } => user_op("user.reset_mfa", user),
        AuthCommand::Token { user, refresh, .. } => Ok(("session.token".into(), json!({"user": user, "refresh": refresh}))),
        AuthCommand::RotateKey { .. } => Ok(("key.rotate".into(), json!({}))),
        // With --to-env, `run` adds the key that it wrote to --key-out.
        AuthCommand::RotateMasterKey { to_env, .. } => Ok(("key.rotate_master".into(), json!({"toEnv": to_env}))),
        AuthCommand::ResetSecrets { .. } => Err(anyhow::anyhow!("reset-secrets is not an op of the control socket")),
        AuthCommand::Provider { command } => provider_request(command),
        AuthCommand::AppPassword { command: AppPasswordCommand::List { user, .. } } => user_op("app_password.list", user),
        AuthCommand::AppPassword { command: AppPasswordCommand::Revoke { user, id, .. } } => {
            // `--all` sends no id: the op then deletes each row of the user. Clap takes exactly one of the two flags.
            let mut args = json!({"user": user});
            if let Some(id) = id {
                args["id"] = Value::from(id.as_str());
            }
            Ok(("app_password.revoke".into(), args))
        }
        AuthCommand::ApiToken { command: ApiTokenCommand::Create { user, scopes, expires_in_days, name, .. } } => {
            let mut args = json!({"user": user, "scopes": scopes, "expiresInDays": expires_in_days});
            if let Some(name) = name {
                args["name"] = Value::from(name.as_str());
            }
            Ok(("api_token.create".into(), args))
        }
        AuthCommand::ApiToken { command: ApiTokenCommand::List { user, .. } } => user_op("api_token.list", user),
        AuthCommand::ApiToken { command: ApiTokenCommand::Revoke { user, id, .. } } => {
            // `--all` sends no id: the op then revokes each token of the user. Clap takes exactly one of the two flags.
            let mut args = json!({"user": user});
            if let Some(id) = id {
                args["id"] = Value::from(id.as_str());
            }
            Ok(("api_token.revoke".into(), args))
        }
        AuthCommand::Settings { command: SettingsCommand::Get { .. } } => Ok(("settings.get".into(), json!({}))),
        AuthCommand::Settings { command: SettingsCommand::Set { key, value, .. } } => {
            let value = ferrobase_json::from_str(value).unwrap_or_else(|_| Value::from(value.as_str()));
            Ok(("settings.set".into(), json!({"key": key, "value": value})))
        }
        AuthCommand::Events { user, event, since, limit, .. } => {
            let mut args = json!({});
            if let Some(user) = user {
                args["user"] = Value::from(user.as_str());
            }
            if let Some(event) = event {
                args["event"] = Value::from(event.as_str());
            }
            if let Some(since) = since {
                args["since"] = Value::from(*since);
            }
            if let Some(limit) = limit {
                args["limit"] = Value::from(*limit);
            }
            Ok(("events.list".into(), args))
        }
    }
}

/// The answer of an error that the CLI makes itself.
pub(crate) fn failure(code: &str, message: &str) -> Value {
    json!({"ok": false, "error": {"code": code, "message": message}})
}

/// The checks of a command that can make the lock file or the database: before them (review 11, item 2) the data
/// directory is made private. The CLI warns about an ACL; `serve` refuses to start unless `--allow-acl` (review 12,
/// item 6). A check that failed counts as an ACL (review 13, item 4).
///
/// # Errors
///
/// The answer of the command when the directory cannot be made private.
pub(crate) fn secure_data(data: &Path) -> Result<(), Value> {
    if let Err(error) = crate::secure_data_dir(data) {
        return Err(failure("storage", &format!("{error:#}")));
    }
    let acl = crate::acl_findings(data);
    if !acl.is_empty() {
        tracing::warn!(
            paths = %crate::describe_acl_findings(&acl),
            "an extended access control list is on these paths of the data directory, or cannot be ruled out: it can let \
             other users read the password hashes or the key file; a server does not start with it unless --allow-acl"
        );
    }
    Ok(())
}

/// Runs `command` (spec 26.1): through the socket, directly, or not at all.
///
/// # Errors
///
/// A secret that cannot be read from stdin. Each other failure is an answer of the socket's form, with exit code 1.
pub async fn run(command: AuthCommand) -> anyhow::Result<Outcome> {
    let common = command.common().clone();
    if let Err(answer) = secure_data(&common.data) {
        return Ok(outcome(&command, &answer, common.json));
    }
    if let AuthCommand::ResetSecrets { yes, .. } = &command {
        let answer = reset_secrets(&common, *yes).await;
        return Ok(outcome(&command, &answer, common.json));
    }
    let (op, mut args) = request(&command)?;
    // The --key-out file that holds the key of this rotation, once it is written.
    let mut key_out_written = None;
    if let AuthCommand::RotateMasterKey { to_env, key_out, .. } = &command {
        match new_env_key(*to_env, key_out.as_deref()) {
            Ok(Some(key)) => {
                args["key"] = Value::from(key.as_str());
                key_out_written = key_out.as_deref();
            }
            Ok(None) => {}
            Err(answer) => return Ok(outcome(&command, &answer, common.json)),
        }
    }
    let mut line = json!({"v": control::VERSION, "op": op, "args": args});
    let inputs = match crate::serve_settings::registry() {
        Ok(registry) => DirectInputs::new(&common.app, &common.public_url, &common.env_file, &common.config, registry),
        Err(error) => return Ok(outcome(&command, &failure("storage", &error.message), common.json)),
    };
    let (mut answer, answer_lost) = send(&common.data, &line, &inputs).await;
    scrub_secrets(&mut line);
    if let Some(path) = key_out_written {
        tell_key_out_fate(&mut answer, path, answer_lost);
    }
    Ok(outcome(&command, &answer, common.json))
}

/// What the direct path (no server) needs beyond the data directory: the flags that give the settings of auth, and the
/// registry of the binary (so the secret keys are those of the binary that runs: `ferrobase-test` has the test keys).
#[derive(Clone)]
pub(crate) struct DirectInputs {
    /// The app directory, for the `package.json` settings.
    pub app: Option<PathBuf>,
    /// The public URL.
    pub public_url: Option<String>,
    /// The `.env` file.
    pub env_file: Option<PathBuf>,
    /// The configuration file.
    pub config: Option<PathBuf>,
    /// The secret keys of `registry`.
    pub secret_keys: Vec<String>,
    registry: Registry,
}

impl DirectInputs {
    pub(crate) fn new(
        app: &Option<PathBuf>,
        public_url: &Option<String>,
        env_file: &Option<PathBuf>,
        config: &Option<PathBuf>,
        registry: Registry,
    ) -> DirectInputs {
        DirectInputs {
            app: app.clone(),
            public_url: public_url.clone(),
            env_file: env_file.clone(),
            config: config.clone(),
            secret_keys: registry.secret_keys().map(String::from).collect(),
            registry,
        }
    }
}

/// Sends the request `line` to the server on `data` through its socket, or runs it directly under the lock of the data
/// directory when no server runs (spec 26.1). The bool is true when the op may have run with no answer back: the socket
/// failed after the request could be sent. `secret.list` makes no file and takes no lock: with no server it reads the
/// keys and times from the database (spec ruling 38).
pub(crate) async fn send(data: &Path, line: &Value, inputs: &DirectInputs) -> (Value, bool) {
    if line["op"] == "secret.list" {
        return send_list(data, line, inputs).await;
    }
    let mut answer_lost = false;
    let answer = match control::reach(data) {
        Ok(Reach::Socket(stream)) => control::call(stream, line).await.unwrap_or_else(|error| {
            answer_lost = true;
            failure(error.code, &error.message)
        }),
        Ok(Reach::Direct(lock)) => match direct(data, inputs, line, lock).await {
            Ok(answer) => answer,
            Err(error) => failure("storage", &format!("{error:#}")),
        },
        Ok(Reach::Unreachable { cause }) => unreachable_answer(cause.as_ref()),
        Err(error) => failure(error.code, &error.message),
    };
    (answer, answer_lost)
}

/// The answer for a data directory that a process holds and whose control socket cannot be used.
pub(crate) fn unreachable_answer(cause: Option<&impl std::fmt::Display>) -> Value {
    match cause {
        Some(cause) => failure(
            "server_unreachable",
            &format!("a server holds the data directory, and runs with no control socket: {cause}; nothing was written"),
        ),
        None => {
            failure("server_unreachable", "a process holds the data directory, and its control socket does not answer; nothing was written")
        }
    }
}

/// `secret.list`: the socket of a running server, else the offline read.
async fn send_list(data: &Path, line: &Value, inputs: &DirectInputs) -> (Value, bool) {
    match control::reach_socket(data) {
        Ok(Some(stream)) => match control::call(stream, line).await {
            Ok(answer) => (answer, false),
            Err(error) => (failure(error.code, &error.message), true),
        },
        Ok(None) => match offline_list(data, inputs) {
            Ok(secrets) => (json!({"ok": true, "result": {"secrets": secrets}}), false),
            Err(answer) => (answer, false),
        },
        Err(error) => (failure(error.code, &error.message), false),
    }
}

/// The stored rows, with the env of this command laid over them: an env value of a key hides its row, and can be empty.
/// A server that starts later has its own environment, which can differ.
fn offline_list(data: &Path, inputs: &DirectInputs) -> Result<Vec<ferrobase_auth::config_secrets::SecretView>, Value> {
    use ferrobase_auth::config_secrets::SecretSource;
    let mut views =
        ferrobase_auth::config_secrets::list_offline_for(data, &inputs.secret_keys).map_err(|error| failure(error.code, &error.message))?;
    let start = AuthStart {
        flags: inputs.public_url.iter().map(|url| ("http.publicUrl".to_string(), url.clone())).collect(),
        set: Vec::new(),
        env_file: inputs.env_file.clone(),
        config: inputs.config.clone(),
        no_config: false,
    };
    let layers = crate::serve_settings::layers(data, inputs.app.as_deref(), None, &start)
        .map_err(|error| failure("storage", &format!("{error:#}")))?;
    for view in &mut views {
        if view.unknown {
            continue;
        }
        if let Some((value, from)) = layers.env.get(&Registry::env_name(&view.key)) {
            view.hidden_by = Some(if from == ferrobase_config::EnvSource::Process { SecretSource::Env } else { SecretSource::EnvFile });
            view.empty = value.is_empty();
        }
    }
    Ok(views)
}

/// Takes each secret out of the args of the request `line` and erases its text (review 32, item 5): the request goes
/// out as a zeroized line, and the copy in the JSON value goes the same way.
pub(crate) fn scrub_secrets(line: &mut Value) {
    let Some(args) = line.get_mut("args").and_then(Value::as_object_mut) else { return };
    for key in ["clientSecret", "password", "passwordHash", "key", "value"] {
        if let Some(Value::String(text)) = args.remove(key) {
            drop(Zeroizing::new(text));
        }
    }
}

/// Adds to a failed answer of `rotate-master-key --to-env` what the `--key-out` file is now (review 13, item 3). The
/// file is never deleted by the command. A failure before the commit did not use the key: the file may be deleted. A
/// lost answer, or a commit whose marker failed, may have used it or did: the file must be kept.
fn tell_key_out_fate(answer: &mut Value, path: &Path, answer_lost: bool) {
    if answer["ok"] == true {
        return;
    }
    let used = answer_lost || answer["error"]["code"] == ferrobase_auth::ops::KEY_MARKER_FAILED;
    let note = if used {
        format!(
            " The key in {} may be the master key of the data now: keep that file, and start the server with {} set to it",
            path.display(),
            ferrobase_auth::secrets::SECRET_KEY_ENV
        )
    } else {
        format!(" The rotation did not commit: the key in {} was not used, and you may delete that file", path.display())
    };
    // The note is a sentence of its own (review 14, item 2): the message before it ends with a full stop.
    let before = answer["error"]["message"].as_str().unwrap_or_default().trim_end();
    let stop = if before.is_empty() || before.ends_with('.') { "" } else { "." };
    let message = format!("{before}{stop}{note}");
    answer["error"]["message"] = Value::from(message);
}

/// The new key of `rotate-master-key --to-env` (review 12, item 1): the command makes it and writes it to `--key-out`
/// before it sends the op, so the key is on disk before the server seals anything with it. `None` without `--to-env`.
/// The error is the answer of the command: `invalid_request` for a missing `--key-out`, one without `--to-env`, or a
/// file that exists.
fn new_env_key(to_env: bool, key_out: Option<&Path>) -> Result<Option<Zeroizing<String>>, Value> {
    match (to_env, key_out) {
        (false, None) => Ok(None),
        (false, Some(_)) => Err(failure("invalid_request", "--key-out goes with --to-env")),
        (true, None) => Err(failure(
            "invalid_request",
            "--to-env needs --key-out <new file>: the command writes the new key there before the rotation, so that it cannot be lost",
        )),
        (true, Some(path)) => {
            let key = Zeroizing::new(ferrobase_auth::random::bytes::<32>().map_err(|error| failure(error.code, &error.message))?);
            let encoded = ferrobase_auth::secrets::write_key_out(path, &key).map_err(|error| failure(error.code, &error.message))?;
            Ok(Some(encoded))
        }
    }
}

/// `reset-secrets --yes` (spec 10, 26.3): only with no server. It takes the lock of the data directory, opens the
/// database as the direct path does, and calls `ops::reset_secrets`. It never writes beside a server.
async fn reset_secrets(common: &Common, yes: bool) -> Value {
    if !yes {
        return failure(
            "invalid_request",
            "reset-secrets deletes each TOTP enrolment, recovery code, provider secret, stored configuration secret and app password, and the TLS certificates and the ACME account, and ends each session: give --yes",
        );
    }
    let lock = match control::reach(&common.data) {
        Ok(Reach::Direct(lock)) => lock,
        Ok(Reach::Socket(_) | Reach::Unreachable { .. }) => {
            return failure(
                "server_running",
                "a server holds this data directory: stop the server first; reset-secrets runs only with no server",
            );
        }
        Err(error) => return failure(error.code, &error.message),
    };
    match reset_directly(common).await {
        Ok(answer) => {
            drop(lock);
            answer
        }
        Err(error) => failure("storage", &format!("{error:#}")),
    }
}

/// The work of `reset-secrets` under the lock. Each step reads or writes files and the database, so the work runs on the
/// blocking pool (fix rounds 1 and 2 of mail-1b Task 3, items R11b and R16).
async fn reset_directly(common: &Common) -> anyhow::Result<Value> {
    let data = common.data.clone();
    let registry = crate::serve_settings::registry()?;
    let inputs = DirectInputs::new(&common.app, &common.public_url, &common.env_file, &common.config, registry);
    ferrobase_log::spawn_blocking(move || reset_blocking(&data, &inputs))
        .await
        .map_err(|_| anyhow::anyhow!("the work of reset-secrets stopped before its end"))?
}

/// The blocking work of [`reset_directly`].
fn reset_blocking(data: &Path, inputs: &DirectInputs) -> anyhow::Result<Value> {
    let (settings, env, max_change_bytes) = match direct_settings(data, inputs)? {
        Ok(loaded) => loaded,
        Err(answer) => return Ok(answer),
    };
    if env.get(ferrobase_auth::secrets::SECRET_KEY_ENV).is_some() {
        return Ok(failure(
            "invalid_request",
            "FERROBASE_SECRET_KEY is set: reset-secrets writes a new key file, which that value would hide; unset it first",
        ));
    }
    drop(env);
    if let Some(refused) = unavailable_packages(data)? {
        return Ok(refused);
    }
    ferrobase_auth::secrets::remove_stale_key_files(data).map_err(|error| anyhow::anyhow!(error.message))?;
    // No `Auth` here (the key is lost): the user changes that are left stay in their table for the next start, and the
    // reset ends each session, which is more than any of them asks (review 15, item 1).
    let database = open_database(data, &settings.manager_roles, max_change_bytes, Box::new(|_| {}))?;
    // The sealed values of the Rust packages go too (ruling 5 of plan mail-1b).
    let wrapped = crate::rust_packages::wrapped_tables()?;
    // The op's code goes to the answer: `invalid_request` for a key that fits (review 12, item 8).
    match ferrobase_auth::ops::reset_secrets(data, &database, &SystemTimer, &wrapped) {
        Ok(deleted) => Ok(json!({"ok": true, "result": {"secretsDeleted": deleted}})),
        Err(error) => Ok(failure(error.code, &error.message)),
    }
}

/// The text of a reset: the keys of the stored secrets that it deleted (never a value), and how to set them again.
fn reset_text(result: &Value) -> String {
    let keys: Vec<&str> = result["secretsDeleted"].as_array().map_or_default(|keys| keys.iter().filter_map(Value::as_str).collect());
    if keys.is_empty() {
        return "reset the secrets: a new master key; no stored configuration secret was deleted\n".to_string();
    }
    format!(
        "deleted the stored secrets: {}; set them again with ferrobase config secret set\n",
        ferrobase_build::printable(&keys.join(", "))
    )
}

/// The exit code and the output of an answer.
fn outcome(command: &AuthCommand, answer: &Value, json: bool) -> Outcome {
    let ok = answer["ok"] == true;
    if json {
        return Outcome { code: if ok { 0 } else { 1 }, stdout: format!("{answer}\n"), stderr: String::new() };
    }
    if !ok {
        let (code, message) = (answer["error"]["code"].as_str().unwrap_or("storage"), answer["error"]["message"].as_str().unwrap_or(""));
        return Outcome { code: 1, stdout: String::new(), stderr: format!("error: {code}: {message}\n") };
    }
    let result = &answer["result"];
    let stdout = match command {
        AuthCommand::RotateMasterKey { to_env: true, key_out: Some(path), .. } => format!(
            "rotated: the new key is in {}; set {} to it (or give the file as --env-file) before the next start\n",
            path.display(),
            ferrobase_auth::secrets::SECRET_KEY_ENV
        ),
        AuthCommand::ResetSecrets { .. } => reset_text(result),
        AuthCommand::CreateUser { invite: true, .. } if result["invite"].is_object() => {
            let mut text = format!("{}\ninvite token: {}\n", result["user"], result["invite"]["token"].as_str().unwrap_or_default());
            if let Some(link) = result["invite"]["link"].as_str() {
                text.push_str("invite link: ");
                text.push_str(link);
                text.push('\n');
            }
            text
        }
        // The text of the new token alone: it is shown this one time.
        AuthCommand::ApiToken { command: ApiTokenCommand::Create { .. } } => format!("{}\n", result["token"].as_str().unwrap_or_default()),
        AuthCommand::Token { .. } => {
            let mut text = format!("{}\n", result["accessToken"].as_str().unwrap_or_default());
            if let Some(refresh) = result["refreshToken"].as_str() {
                text.push_str(refresh);
                text.push('\n');
            }
            text
        }
        _ => format!("{result}\n"),
    };
    Outcome { code: 0, stdout, stderr: String::new() }
}

/// The direct path (spec 26.1): under the lock, the settings, the master key, the database with the core schema, the
/// pending core migrations (the check of `serve`: a changed migration stops it), the auth tables and the guard, then
/// `Auth` with no sockets, and the same `dispatch` as the socket with the actor `cli`. The next start reads the result.
/// The settings of the direct path: the flags of `common`, the environment, the `.env` file and `--app`. A settings
/// error keeps its code (review 11, item 6): a missing public URL is `invalid_request`.
fn direct_settings(data: &Path, inputs: &DirectInputs) -> anyhow::Result<Result<(AuthSettings, EnvValues, u64), Value>> {
    let start = AuthStart {
        flags: inputs.public_url.iter().map(|url| ("http.publicUrl".to_string(), url.clone())).collect(),
        set: Vec::new(),
        env_file: inputs.env_file.clone(),
        config: inputs.config.clone(),
        no_config: false,
    };
    match crate::load_auth_settings_of(inputs.app.as_deref(), data, None, &start, &inputs.registry) {
        Ok(loaded) => {
            if inputs.app.is_none() {
                tracing::warn!("no --app: this command uses the default password rules and roles, not those of the app's package.json");
            }
            Ok(Ok(loaded))
        }
        Err(error) => match error.downcast_ref::<ferrobase_auth::AuthError>() {
            Some(refused) => Ok(Err(failure(refused.code, &refused.message))),
            None => Err(error),
        },
    }
}

/// The auth service of the direct path (fact F30), for a command that holds the lock: the settings, the master key (a
/// rotation that a stop cut is settled), the database with its migrations and the service with no sockets. The caller
/// drops the service (and with it the database) before it drops the lock.
///
/// # Errors
/// A failure of the open; `Ok(Err(answer))` is the answer of a settings error that keeps its code.
pub(crate) async fn open_direct(data: &Path, inputs: &DirectInputs) -> anyhow::Result<Result<Arc<Auth>, Value>> {
    Ok(open_direct_parts(data, inputs).await?.map(|(auth, _)| auth))
}

/// The service of the direct path and the cell of its user changes.
type DirectAuth = (Arc<Auth>, Arc<UserChanges>);

/// [`open_direct`] with the cell of the user changes, which a command that changes users settles before it closes. Each
/// step reads or writes files and the database, so the work runs on the blocking pool (as `reset_directly` does).
async fn open_direct_parts(data: &Path, inputs: &DirectInputs) -> anyhow::Result<Result<DirectAuth, Value>> {
    let (data, inputs) = (data.to_path_buf(), inputs.clone());
    ferrobase_log::spawn_blocking(move || open_direct_blocking(&data, &inputs))
        .await
        .map_err(|_| anyhow::anyhow!("the open of the direct path stopped before its end"))?
}

/// The blocking work of [`open_direct_parts`].
fn open_direct_blocking(data: &Path, inputs: &DirectInputs) -> anyhow::Result<Result<DirectAuth, Value>> {
    // First: a refused command changes nothing on disk (fix round 1 of mail-1b Task 3, item R11).
    if let Some(refused) = unavailable_packages(data)? {
        return Ok(Err(refused));
    }
    // A ledger of an older Ferrobase (its built-in package was named `core`) stops the command here, on a read-only
    // connection: the key files, the open of the database and the runner below all write before the runner's own check.
    if let Some(conn) = crate::operation::record::read_only(data)? {
        ferrobase_migrate::refuse_old_builtin_ledger(&conn).map_err(|error| anyhow::anyhow!("{}: {error}", error.code()))?;
    }
    let (settings, env, max_change_bytes) = match direct_settings(data, inputs)? {
        Ok(loaded) => loaded,
        Err(answer) => return Ok(Err(answer)),
    };
    ferrobase_auth::secrets::remove_stale_key_files(data).map_err(|error| anyhow::anyhow!(error.message))?;
    let wrapped = crate::rust_packages::wrapped_tables()?;
    let (master, source) = MasterKey::load(data, &env, &wrapped).map_err(|error| anyhow::anyhow!(error.message))?;
    // The env stays until `AuthParts` is built: the secrets service keeps the values of the secret keys.
    let secret_keys = inputs.secret_keys.clone();
    // The user changes that a stop left, and those of this command, reach the same handler as in `serve` (review 15,
    // item 1).
    let user_changes = UserChanges::new();
    let database = open_database(data, &settings.manager_roles, max_change_bytes, user_changes.callback())?;
    // A master key rotation that a stop cut (spec 10), as at the start of `serve`.
    let master = master.settle(data, &database, &source).map_err(|error| anyhow::anyhow!(error.message))?;
    let auth = Auth::open(AuthParts {
        db: Arc::new(database),
        data: data.to_path_buf(),
        settings,
        master,
        timer: Arc::new(SystemTimer),
        mailer: Arc::new(CaptureMailer::new(data).map_err(|error| anyhow::anyhow!(error.message))?),
        // The direct path has the default templates (ruling 10).
        templates: Arc::new(ferrobase_mail::templates::Templates::load(None, ferrobase_auth::mail::AUTH_TEMPLATES)?),
        sockets: Arc::new(NoSockets),
        secret_keys,
        restart_keys: std::collections::BTreeSet::new(),
        repeat_keys: crate::npm_settings::repeat_keys_of(&inputs.secret_keys),
        env,
        package_wrapped: wrapped,
        // The direct path serves no request: its throttle counts as a server's does.
        throttles: ferrobase_auth::throttle::Throttles::Counted,
    })
    .map_err(|error| anyhow::anyhow!(error.message))?;
    user_changes.attach(&auth).map_err(|error| anyhow::anyhow!(error.message))?;
    Ok(Ok((auth, user_changes)))
}

/// The answer `package_unavailable` when the database of `data` has a Rust package installed that this binary does not
/// hold (as `serve` refuses to start then): its wrapped table would not be in the list, so a rotation would leave its
/// sealed values with the old key, a reset would leave them, and a key load could make a new key over them.
fn unavailable_packages(data: &Path) -> anyhow::Result<Option<Value>> {
    let missing = crate::rust_packages::unavailable_installed(data)?;
    if missing.is_empty() {
        return Ok(None);
    }
    Ok(Some(failure(
        "package_unavailable",
        &format!(
            "the Rust packages {} are installed, and this binary does not have them; use the binary that has them",
            missing.join(", ")
        ),
    )))
}

async fn direct(data: &Path, inputs: &DirectInputs, line: &Value, lock: ferrobase_log::spawn::FileLock) -> anyhow::Result<Value> {
    // The direct path has no JS pool, so no seat rule runs here (ruling R8 of the seat plan): the operator, who holds the
    // data directory, is told. The mark is read before the open, with a read-only connection; a mark that cannot be read
    // gives the line too. The line comes only after the open succeeded, so a refused open (`package_unavailable`) prints
    // no line for an op that did not run.
    let not_checked = seat_granting(line) && crate::seat_code::marked(data).unwrap_or(true);
    let (auth, user_changes) = match open_direct_parts(data, inputs).await? {
        Ok(opened) => opened,
        Err(answer) => return Ok(answer),
    };
    if not_checked {
        eprintln!("{}", crate::seat_code::NOT_CHECKED);
    }
    let request: ControlRequest = ferrobase_json::from_value(line.clone()).context("the request")?;
    let answer = control::dispatch(&auth, &Actor::Cli { uid: control::own_uid() }, request).await;
    // The changes of this command are handled before the database closes; a row that is still left goes at the next
    // start.
    user_changes.settled().await;
    // The mails of this command go before the service closes (the mail queue drops what still waits at its close).
    auth.mails_settled().await;
    // The database closes before the lock goes.
    drop(auth);
    drop(lock);
    Ok(answer)
}

/// True for a request whose op can give a user a seat: `user.create` (also an invite), `user.set_role`, `user.enable`, and
/// `user.set_superuser` with `on`. A superuser removal never runs the seat rule.
fn seat_granting(line: &Value) -> bool {
    match line["op"].as_str() {
        Some("user.create" | "user.set_role" | "user.enable") => true,
        Some("user.set_superuser") => line["args"]["on"] == true,
        _ => false,
    }
}

/// The database of `data` with the core schema, its pending core migrations run, and the auth tables and guard.
fn open_database(
    data: &Path,
    manager_roles: &[String],
    max_change_bytes: u64,
    on_user_changes: Box<dyn Fn(Vec<ferrobase_data::UserChange>) + Send>,
) -> anyhow::Result<Database> {
    let compiled = core_package::compiled_schema(manager_roles).context("the core schema")?;
    let mut schema = Schema::from_compiled(&PackageName::builtin(), &compiled).context("the core schema")?;
    schema.validate().context("the core schema")?;
    let db_dir = data.join("db");
    // `Database::open` makes the directory itself, after its refusal of a cut restore: no directory is made before it.
    let database = Database::open(&db_dir, schema, Options { on_user_changes, max_change_bytes, ..Options::default() })
        .with_context(|| format!("cannot open the database in {}", db_dir.display()))?;
    let migrations = vec![core_package::migrations()];
    database
        .with_writer(move |conn| ferrobase_migrate::up(conn, &migrations))
        .context("the migrations did not run")?
        .with_context(|| format!("the core migrations of the database in {} failed", db_dir.display()))?;
    ferrobase_auth::schema::install(&database).map_err(|error| anyhow::anyhow!(error.message))?;
    Ok(database)
}
