//! The parse of the arguments of `ferrobase remote`, and its usage errors. clap stops at the first error, so the scan
//! for `--json` reads the raw arguments: a usage error with `--json` is one JSON document too (spec 2c).

use std::ffi::OsString;

use clap::{CommandFactory, Parser, error::ErrorKind};

use crate::cli::{FileCommand, RecordCommand, RemoteCli, RemoteCommand};

/// A parse that did not give a command: a usage error, or the text of `--help` or `--version`.
#[derive(Debug)]
pub struct UsageFailure {
    /// True when `--json` or `--ndjson` is in the arguments before `--`: the error is also one JSON document.
    pub json: bool,
    /// The text of clap: the error with the usage, or the help or the version.
    pub text: String,
    /// True for `--help` and `--version`: the text goes to stdout and the exit code is 0.
    pub help: bool,
}

impl UsageFailure {
    /// The message of the error document: the first line of the text, with no `error: ` prefix.
    #[must_use]
    pub fn message(&self) -> String {
        let first = self.text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("usage error");
        first.strip_prefix("error:").map_or(first, str::trim).to_owned()
    }
}

/// Parses the arguments after `ferrobase remote`.
///
/// # Errors
///
/// A [`UsageFailure`] for a usage error, for `--all` with `--json`, for `--json` with `--ndjson`, for `--ndjson` with
/// a command other than `record list --all`, for `--output -` with `--json`, for `file download --force` with no
/// `--output`, and for `--help` and `--version`.
pub fn parse(args: &[OsString]) -> Result<RemoteCli, UsageFailure> {
    let json = asks_for_json(args);
    let all = std::iter::once(OsString::from("ferrobase remote")).chain(args.iter().cloned());
    let cli = RemoteCli::try_parse_from(all).map_err(|error| UsageFailure { json, help: !error.use_stderr(), text: error.to_string() })?;
    match stream_refusal(&cli) {
        Some(message) => {
            let error = RemoteCli::command().error(ErrorKind::ArgumentConflict, message);
            Err(UsageFailure { json, help: false, text: error.to_string() })
        }
        None => Ok(cli),
    }
}

/// True when `--json` or `--ndjson` is one of the arguments before `--` (after it each argument is a value).
fn asks_for_json(args: &[OsString]) -> bool {
    args.iter().take_while(|arg| *arg != "--").any(|arg| arg == "--json" || arg == "--ndjson")
}

/// The refusal of the stream options: `--all` gives a stream, so it needs `--ndjson`, not `--json`; `--json` and
/// `--ndjson` are not given together; `--ndjson` is only for `record list --all`. Also the refusal of `file download
/// --force` with no `--output`.
fn stream_refusal(cli: &RemoteCli) -> Option<&'static str> {
    let all = matches!(&cli.command, RemoteCommand::Record { command: RecordCommand::List(list) } if list.all);
    if cli.global.json && cli.global.ndjson {
        return Some("--json and --ndjson cannot be used together: give one");
    }
    if all && cli.global.json {
        return Some("--all gives a stream of records: use --ndjson in place of --json");
    }
    if cli.global.ndjson && !all {
        return Some("--ndjson is only for `record list --all`: use --json");
    }
    if cli.global.json && to_stdout(&cli.command) {
        return Some("--output - writes the body on stdout, so --json cannot give a document: give a file to --output");
    }
    if matches!(&cli.command, RemoteCommand::File { command: FileCommand::Download { output: None, force: true, .. } }) {
        // With no --output the name comes from the server (the user who uploaded the file chose it), so only a path
        // that the caller names can be replaced.
        return Some("--force replaces only the file of --output: give --output");
    }
    None
}

/// True when the command writes an answer body on stdout (`--output -` of `file download` and `route`).
fn to_stdout(command: &RemoteCommand) -> bool {
    let output = match command {
        RemoteCommand::File { command: FileCommand::Download { output, .. } } => output,
        RemoteCommand::Route(route) => &route.output,
        _ => return false,
    };
    output.as_deref() == Some("-")
}
