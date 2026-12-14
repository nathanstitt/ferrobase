//! `ferrobase logs`: read the log database of a data directory (ruling 16).
//!
//! The command makes and changes nothing: not the data directory, not `db/`, not a `-wal` file. It checks the file
//! before it reads it, and it prints each text escaped, so a line of the log cannot move the terminal or forge a line.

use std::path::PathBuf;

use ferrobase_log::line::parse_level;
use ferrobase_log::read::{Query, ReadLine, Since, check_file_as, read};
use serde_json::{Value, json};

use crate::build_command::{json_line, printable};
use crate::migrate::Outcome;

const LEVEL_REFUSAL: &str = "--level takes error, warn, info, debug or trace";
const MORE_NOTE: &str = "(more lines match: use --limit or --since)\n";

/// The flags of `ferrobase logs`.
#[derive(Debug, Clone, clap::Args)]
pub struct LogsArgs {
    /// The data directory. It is read, never made or changed.
    #[arg(long)]
    pub data: PathBuf,
    /// The lowest level that is shown: error, warn, info, debug or trace (default trace).
    #[arg(long)]
    pub level: Option<String>,
    /// Show lines since `<n>s`, `<n>m`, `<n>h` or `<n>d` ago (1 to 9 digits), or since an RFC 3339 time such as
    /// `2026-12-13T10:00:00Z`. No other form is read.
    #[arg(long)]
    pub since: Option<String>,
    /// Show lines whose message or fields hold this text (case-sensitive).
    #[arg(long)]
    pub grep: Option<String>,
    /// The most lines: the newest ones that match, shown oldest first.
    #[arg(long, default_value_t = 1_000, value_parser = clap::value_parser!(u32).range(1..=100_000))]
    pub limit: u32,
    /// Print one JSON object.
    #[arg(long)]
    pub json: bool,
}

/// `ferrobase logs` (ruling 16).
#[must_use]
pub fn run(args: &LogsArgs) -> Outcome {
    match lines_of(args) {
        Ok((lines, more)) => success(&lines, more, args.json),
        Err(message) => failure(&message, args.json),
    }
}

fn lines_of(args: &LogsArgs) -> Result<(Vec<ReadLine>, bool), String> {
    let min_level = match args.level.as_deref() {
        None => tracing::Level::TRACE,
        Some(text) => parse_level(text).and_then(tracing::level_filters::LevelFilter::into_level).ok_or(LEVEL_REFUSAL)?,
    };
    let since = args.since.as_deref().map(Since::parse).transpose().map_err(|error| error.to_string())?;
    let query = Query { min_level, since, grep: args.grep.clone(), limit: args.limit };
    let file = check_file_as(&args.data, nix::unistd::geteuid().as_raw()).map_err(|error| error.to_string())?;
    read(&file, &query, now_ms()).map_err(|error| error.to_string())
}

fn now_ms() -> i64 {
    let since_epoch = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    i64::try_from(since_epoch.as_millis()).unwrap_or(i64::MAX)
}

fn success(lines: &[ReadLine], more: bool, as_json: bool) -> Outcome {
    if as_json {
        let answer = json!({"lines": lines, "more": more});
        return Outcome { code: 0, stdout: json_line(&answer), stderr: String::new() };
    }
    let stdout = lines.iter().map(|line| format!("{}\n", text_of(line))).collect();
    let stderr = if more { MORE_NOTE.to_owned() } else { String::new() };
    Outcome { code: 0, stdout, stderr }
}

/// One line: `<at> <LEVEL> <target>: <message> <name>=<JSON value>… [request_id=<id>]`. The whole text is escaped, so
/// a line break or a control character in a message, a name or a value stays inside its line.
fn text_of(line: &ReadLine) -> String {
    let mut text = format!("{} {} {}: {}", line.at, line.level.to_uppercase(), line.target, line.message);
    if let Value::Object(fields) = &line.fields {
        for (name, value) in fields {
            text.push_str(&format!(" {name}={value}"));
        }
    }
    if let Some(id) = &line.request_id {
        text.push_str(&format!(" request_id={id}"));
    }
    escaped(&text)
}

/// `text` with each control, bidi and format character escaped (see `printable`), and also the line and paragraph
/// separators (some viewers break a line at them) and the backslash, so that the escaped form of a control character
/// cannot be faked by a message that holds the same text.
fn escaped(text: &str) -> String {
    text.chars().fold(String::with_capacity(text.len()), |mut out, c| {
        match c {
            '\\' => out.push_str("\\\\"),
            '\u{2028}' | '\u{2029}' => out.extend(c.escape_unicode()),
            _ => out.push_str(&printable(c.encode_utf8(&mut [0; 4]))),
        }
        out
    })
}

fn failure(message: &str, as_json: bool) -> Outcome {
    if as_json {
        let answer = json!({"ok": false, "error": {"code": "logs_failed", "message": message}});
        return Outcome { code: 1, stdout: json_line(&answer), stderr: String::new() };
    }
    Outcome { code: 1, stdout: String::new(), stderr: format!("error: {}\n", printable(message)) }
}
