//! `ferrobase push devices|remove|test|captured` (plan 1e-7, ruling 20).
//!
//! Each command goes through the control socket of the running server and nothing else: the devices, the capture ring and
//! the send belong to the process that runs. With no server the command exits 1 with `server_not_running` and makes no
//! file (`reach_socket` takes no lock). No output holds a device token, a title, a body or a data value, except the
//! payload lines of `captured`, which the server wrote without a token.
use std::path::Path;

use ferrobase_auth::control;
use serde_json::{Value, json};

use crate::auth_command::failure;
use crate::migrate::Outcome;

/// The commands of ruling 20.
#[derive(Debug, Clone)]
pub enum PushCommand {
    /// The devices of a user.
    Devices {
        /// A user id or an email.
        user: String,
    },
    /// Removes a device.
    Remove {
        /// The id of the device.
        id: String,
    },
    /// Sends a test push to the devices of a user.
    Test {
        /// A user id or an email.
        user: String,
        /// `--title`.
        title: Option<String>,
        /// `--body`.
        body: Option<String>,
    },
    /// The last captured pushes.
    Captured,
}

impl PushCommand {
    /// The name of the op and its arguments.
    fn request(&self) -> Value {
        let (op, args) = match self {
            PushCommand::Devices { user } => ("push.devices", json!({ "user": user })),
            PushCommand::Remove { id } => ("push.remove", json!({ "id": id })),
            PushCommand::Test { user, title, body } => {
                let mut args = json!({ "user": user });
                if let Some(title) = title {
                    args["title"] = json!(title);
                }
                if let Some(body) = body {
                    args["body"] = json!(body);
                }
                ("push.test", args)
            }
            PushCommand::Captured => ("push.captured", json!({})),
        };
        json!({"v": control::VERSION, "op": op, "args": args})
    }

    /// The text form of the `result` of the op.
    ///
    /// # Errors
    /// The failure answer `bad_answer` (fixed text) when the result does not have the members of the op: a number that is
    /// not there is never printed as 0.
    fn text(&self, result: &Value) -> Result<String, Value> {
        let bad = || failure("bad_answer", "the answer of the server is not valid");
        match self {
            PushCommand::Devices { .. } => lines(result["devices"].as_array(), device_line).ok_or_else(bad),
            PushCommand::Remove { .. } => match result["removed"].as_bool() {
                Some(true) => Ok("removed\n".to_owned()),
                Some(false) => Ok("no such device\n".to_owned()),
                None => Err(bad()),
            },
            PushCommand::Test { .. } => {
                let number = |name: &str| result[name].as_u64().ok_or_else(bad);
                // With `capture` the push went to the file: say so, not "sent".
                let verb = match result["transport"].as_str() {
                    Some("capture") => "captured",
                    Some("send") => "sent",
                    _ => return Err(bad()),
                };
                Ok(format!("{verb} {}, failed {}, disabled {}\n", number("sent")?, number("failed")?, number("disabled")?))
            }
            PushCommand::Captured => lines(result["pushes"].as_array(), push_line).ok_or_else(bad),
        }
    }
}

/// One line for each item; `None` when there is no list.
fn lines(items: Option<&Vec<Value>>, line: fn(&Value) -> String) -> Option<String> {
    items.map(|items| items.iter().map(|item| format!("{}\n", line(item))).collect())
}

/// RFC 3339 of a time in milliseconds.
fn time_of(ms: &Value) -> String {
    crate::ota::rfc3339(u64::try_from(ms.as_i64().unwrap_or(0) / 1000).unwrap_or(0))
}

/// `<id>  <platform>  <environment>  <bundle>  seen <RFC 3339>  [disabled <reason>]`.
fn device_line(device: &Value) -> String {
    let field = |name: &str| device[name].as_str().unwrap_or("");
    let mut line = format!(
        "{}  {}  {}  {}  seen {}",
        field("id"),
        field("platform"),
        field("environment"),
        field("bundle"),
        time_of(&device["lastSeenAt"])
    );
    if !device["disabledAt"].is_null() {
        line.push_str(&format!("  disabled {}", field("disabledReason")));
    }
    line
}

/// `<RFC 3339>  <platform>  <device>  <payload JSON>`.
fn push_line(push: &Value) -> String {
    format!(
        "{}  {}  {}  {}",
        time_of(&push["at"]),
        push["platform"].as_str().unwrap_or(""),
        push["device"].as_str().unwrap_or(""),
        push["payload"]
    )
}

/// Runs a command.
///
/// # Errors
/// None: each failure is an `Outcome` with exit 1.
pub async fn run(data: &Path, json: bool, command: PushCommand) -> anyhow::Result<Outcome> {
    Ok(outcome(json, ask(data, &command).await.and_then(|result| command.text(&result).map(|text| (text, result)))))
}

/// The `result` of the op on the server that runs on `data`, or the failure answer.
async fn ask(data: &Path, command: &PushCommand) -> Result<Value, Value> {
    let stream = match control::reach_socket(data) {
        Ok(Some(stream)) => stream,
        Ok(None) => return Err(failure("server_not_running", "this command needs the running server")),
        Err(error) => return Err(failure(error.code, &error.message)),
    };
    let answer = control::call(stream, &command.request()).await.map_err(|error| failure(error.code, &error.message))?;
    if answer["ok"] == true { Ok(answer["result"].clone()) } else { Err(answer) }
}

fn outcome(json: bool, result: Result<(String, Value), Value>) -> Outcome {
    match result {
        Ok((_, result)) if json => Outcome { code: 0, stdout: format!("{result}\n"), stderr: String::new() },
        Ok((text, _)) => Outcome { code: 0, stdout: text, stderr: String::new() },
        Err(answer) if json => Outcome { code: 1, stdout: format!("{answer}\n"), stderr: String::new() },
        Err(answer) => {
            let code = answer["error"]["code"].as_str().unwrap_or("storage");
            let message = answer["error"]["message"].as_str().unwrap_or("");
            Outcome { code: 1, stdout: String::new(), stderr: format!("error: {code}: {message}\n") }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_command() -> PushCommand {
        PushCommand::Test { user: "a".to_owned(), title: None, body: None }
    }

    /// An answer that lacks a member is a failure with a fixed text, never a count of 0 or an empty list.
    #[test]
    fn a_malformed_answer_fails() {
        let commands = [
            (test_command(), json!({})),
            (test_command(), json!({ "transport": "send", "sent": 1, "failed": 0 })),
            (test_command(), json!({ "transport": "other", "sent": 1, "failed": 0, "disabled": 0 })),
            (test_command(), json!({ "sent": "1", "failed": 0, "disabled": 0 })),
            (PushCommand::Devices { user: "a".to_owned() }, json!({})),
            (PushCommand::Captured, json!({ "pushes": "none" })),
            (PushCommand::Remove { id: "x".to_owned() }, json!({ "removed": "yes" })),
        ];
        for (command, result) in commands {
            let answer = command.text(&result).expect_err(&format!("{result}"));
            let outcome = outcome(false, Err(answer));
            assert_eq!(outcome.code, 1, "{result}");
            assert_eq!(outcome.stderr, "error: bad_answer: the answer of the server is not valid\n", "{result}");
        }
        // The twin: a good answer of each command is text.
        let good = [
            (test_command(), json!({ "transport": "send", "sent": 2, "failed": 1, "disabled": 0 }), "sent 2, failed 1, disabled 0\n"),
            (
                test_command(),
                json!({ "transport": "capture", "sent": 1, "failed": 0, "disabled": 0 }),
                "captured 1, failed 0, disabled 0\n",
            ),
            (PushCommand::Devices { user: "a".to_owned() }, json!({ "devices": [] }), ""),
            (PushCommand::Captured, json!({ "pushes": [] }), ""),
            (PushCommand::Remove { id: "x".to_owned() }, json!({ "removed": false }), "no such device\n"),
        ];
        for (command, result, text) in good {
            assert_eq!(command.text(&result), Ok(text.to_owned()), "{result}");
        }
    }
}
