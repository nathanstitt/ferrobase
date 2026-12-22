//! The client of `ferrobase remote`: it uses an app server over the network as a user (spec
//! `docs/specs/2026-12-21-remote-cli-design.md`). It has no dependency on the server crates, so a small program
//! without the server can use it.
//!
//! The binary gives the arguments after `remote` to [`run`], which parses them itself and writes its own streams:
//! stdout holds the result only, `--json` gives exactly one JSON document (also for a usage error), and the exit code
//! is one of [`Exit`].

pub mod body;
pub mod cli;
pub mod contexts;
pub mod env;
pub mod error;
pub mod exit;
pub mod http;
pub mod ids;
pub mod io;
pub mod output;
pub mod private_fs;
pub mod store;
pub mod usage;

use std::ffi::OsString;
use std::io::Write as _;

pub use env::Env;
pub use error::RemoteError;
pub use exit::Exit;
pub use io::Io;

use crate::{
    cli::{ContextCommand, FileCommand, RecordCommand, RemoteCli, RemoteCommand},
    output::{ErrorDoc, Out},
    usage::UsageFailure,
};

/// Runs one remote command with the arguments after `ferrobase remote`, and gives its exit code.
pub async fn run(args: Vec<OsString>, env: Env, mut io: Io) -> u8 {
    let cli = match usage::parse(&args) {
        Ok(cli) => cli,
        Err(failure) => return usage_failure(&failure, &mut io),
    };
    let json = cli.global.json || cli.global.ndjson;
    let result = dispatch(cli, &env).await;
    let mut out = Out::new(&mut io, json);
    let (written, exit) = match result {
        Ok(doc) => (out.success(doc), Exit::Success),
        Err(error) => (out.error(&error), error.exit),
    };
    if written.is_ok() { exit.code() } else { Exit::Failure.code() }
}

/// Writes a [`UsageFailure`] and gives its exit code: the help or the version text on stdout and 0; else the clap
/// text on stderr, with `--json` the document of the code `usage` on stdout, and 2.
fn usage_failure(failure: &UsageFailure, io: &mut Io) -> u8 {
    if failure.help {
        let written = write!(io.stdout, "{}", failure.text).and_then(|()| io.stdout.flush());
        return if written.is_ok() { Exit::Success.code() } else { Exit::Failure.code() };
    }
    // With --json the document is the contract: it goes first, and a failed stderr after it does not count.
    let document = failure.json.then(|| {
        let doc = ErrorDoc::of(&RemoteError::usage(failure.message()));
        writeln!(io.stdout, "{doc}").and_then(|()| io.stdout.flush())
    });
    // The clap text is ours, with the arguments of the caller in it: escaped as each other text of the client.
    let text = write!(io.stderr, "{}", output::terminal_safe(&failure.text)).and_then(|()| io.stderr.flush());
    if document.unwrap_or(text).is_ok() { Exit::Usage.code() } else { Exit::Failure.code() }
}

/// Runs the parsed command. The commands come in later steps of the plan; until then each one is `not_implemented`.
async fn dispatch(cli: RemoteCli, env: &Env) -> Result<serde_json::Map<String, serde_json::Value>, RemoteError> {
    let _ = env;
    Err(RemoteError::not_implemented(command_name(&cli.command)))
}

/// The name of a command for a message, such as `record list`.
fn command_name(command: &RemoteCommand) -> &'static str {
    match command {
        RemoteCommand::Login(_) => "login",
        RemoteCommand::Status => "status",
        RemoteCommand::Context { command: ContextCommand::List } => "context list",
        RemoteCommand::Context { command: ContextCommand::Use { .. } } => "context use",
        RemoteCommand::Context { command: ContextCommand::Remove { .. } } => "context remove",
        RemoteCommand::Logout(_) => "logout",
        RemoteCommand::Record { command } => match command {
            RecordCommand::List(_) => "record list",
            RecordCommand::Get { .. } => "record get",
            RecordCommand::Create { .. } => "record create",
            RecordCommand::Update { .. } => "record update",
            RecordCommand::Delete { .. } => "record delete",
            RecordCommand::Batch { .. } => "record batch",
        },
        RemoteCommand::Call(_) => "call",
        RemoteCommand::Route(_) => "route",
        RemoteCommand::File { command: FileCommand::Upload { .. } } => "file upload",
        RemoteCommand::File { command: FileCommand::Download { .. } } => "file download",
    }
}
