//! The client of `ferrobase remote`: it uses an app server over the network as a user (spec
//! `docs/specs/2026-12-21-remote-cli-design.md`). It has no dependency on the server crates, so a small program
//! without the server can use it.
//!
//! The binary gives the arguments after `remote` to [`run`], which parses them itself and writes its own streams:
//! stdout holds the result only, `--json` gives exactly one JSON document (also for a usage error), and the exit code
//! is one of [`Exit`].

pub mod body;
pub mod cli;
pub mod commands;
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
pub mod wire;

use std::{
    ffi::OsString,
    io::Write as _,
    sync::{Arc, Mutex},
};

pub use env::Env;
pub use error::RemoteError;
pub use exit::Exit;
pub use io::Io;

use crate::{
    cli::{FileCommand, RecordCommand, RemoteCli, RemoteCommand},
    commands::{Done, Form, Run, SharedWriter},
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
    // The notes of a command and the `--verbose` lines share stderr with the error text that `Out` writes at the end.
    let stderr = SharedWriter(Arc::new(Mutex::new(std::mem::replace(&mut io.stderr, Box::new(std::io::sink())))));
    io.stderr = Box::new(stderr.clone());
    let stdin = std::mem::replace(&mut io.stdin, Box::new(std::io::empty()));
    let RemoteCli { global, command } = cli;
    let mut run = Run { global: &global, env: &env, stderr, stdin: Some(stdin) };
    // `record list --all` writes its stream while it reads, not one document at the end.
    let command = match command {
        RemoteCommand::Record { command: RecordCommand::List(list) } if list.all => {
            return commands::record::list_all(&mut run, list, &mut io).await.code();
        }
        other => other,
    };
    let result = dispatch(command, &mut run, io.stdout.as_mut()).await;
    let mut out = Out::new(&mut io, json);
    let (written, exit) = match result {
        Ok((doc, Form::Lines)) => (out.success_lines(doc), Exit::Success),
        Ok((doc, Form::Json)) => (out.success(doc), Exit::Success),
        Ok((_, Form::Quiet)) => (Ok(()), Exit::Success),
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

/// Runs the parsed command. `stdout` is for a command that writes an answer body itself (`--output -`).
async fn dispatch(command: RemoteCommand, run: &mut Run<'_>, stdout: &mut (dyn std::io::Write + Send)) -> Result<Done, RemoteError> {
    match command {
        RemoteCommand::Login(args) => commands::login::login(run, args).await,
        RemoteCommand::Status => commands::status::status(run).await,
        RemoteCommand::Context { command } => commands::context::context(run, command).await,
        RemoteCommand::Logout(args) => commands::logout::logout(run, args).await,
        RemoteCommand::Record { command: RecordCommand::List(args) } => commands::record::list(run, args).await,
        RemoteCommand::Record { command: RecordCommand::Get { address, id } } => commands::record::get(run, &address, &id).await,
        RemoteCommand::Record { command: RecordCommand::Create { address, data, write } } => {
            commands::record::create(run, address, &data, write).await
        }
        RemoteCommand::Record { command: RecordCommand::Update { address, id, data, write } } => {
            commands::record::update(run, address, id, &data, write).await
        }
        RemoteCommand::Record { command: RecordCommand::Delete { address, id, yes, write } } => {
            commands::record::delete(run, address, id, yes, write).await
        }
        RemoteCommand::Record { command: RecordCommand::Batch { data, write } } => commands::record::batch(run, &data, write).await,
        RemoteCommand::Call(args) => commands::call::call(run, &args.name, args.data.as_deref()).await,
        RemoteCommand::Route(args) => commands::route::route(run, args, stdout).await,
        RemoteCommand::File { command: FileCommand::Upload { path, name } } => commands::file::upload(run, &path, name).await,
        RemoteCommand::File { command: FileCommand::Download { id, output, force } } => {
            commands::file::download(run, &id, (output.as_deref(), force), stdout).await
        }
    }
}
