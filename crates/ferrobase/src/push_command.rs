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
    fn text(&self, result: &Value) -> String {
        match self {
            PushCommand::Devices { .. } => lines(result["devices"].as_array(), device_line),
            PushCommand::Remove { .. } => {
                if result["removed"] == true {
                    "removed\n".to_owned()
                } else {
                    "no such device\n".to_owned()
                }
            }
            PushCommand::Test { .. } => {
                let number = |name: &str| result[name].as_u64().unwrap_or(0);
                format!("sent {}, failed {}, disabled {}\n", number("sent"), number("failed"), number("disabled"))
            }
            PushCommand::Captured => lines(result["pushes"].as_array(), push_line),
        }
    }
}

/// One line for each item.
fn lines(items: Option<&Vec<Value>>, line: fn(&Value) -> String) -> String {
    items.map(|items| items.iter().map(|item| format!("{}\n", line(item))).collect()).unwrap_or_default()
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
    Ok(outcome(json, ask(data, &command).await.map(|result| (command.text(&result), result))))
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
