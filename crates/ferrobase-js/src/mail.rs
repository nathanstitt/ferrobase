//! `mail` of server code (plan 1e-3, Task 8; ruling 17): the side request `mail.send`, which hands one mail to the mail
//! service of the pool.
//!
//! The JS half sends only primitive values in an object with no prototype (`web/mail.js`). This half reads each field
//! again and trusts none: sizes, the one-of rule, the name of a template and the data are checked here, on the bytes
//! that arrived. No address, subject, text or data goes into a log line, an error message or a `Debug` text.
use std::fmt;
use std::future::Future;
use std::pin::Pin;

use serde_json::{Value, json};

use crate::side::{SideContext, Taken, error_message, unavailable_here};

/// The longest address (`to`, `replyTo`) in bytes.
const MAX_ADDRESS_BYTES: usize = 254;
/// The longest subject in bytes.
const MAX_SUBJECT_BYTES: usize = 512;
/// The longest text or HTML part in bytes.
const MAX_BODY_BYTES: usize = 1024 * 1024;
/// The longest JSON text of the data of a template.
const MAX_DATA_BYTES: usize = 64 * 1024;

/// What a mail of server code holds (ruling 18). `Debug` prints the kind of content only.
#[derive(Clone, PartialEq)]
pub enum AppMailContent {
    /// A subject and a text that the app wrote, with an optional HTML part.
    Given {
        /// The subject: one line, 1 to 512 bytes at most.
        subject: String,
        /// The text part: at most 1 MiB.
        text: String,
        /// The HTML part: at most 1 MiB.
        html: Option<String>,
    },
    /// A template of the app, with the data that it renders.
    Template {
        /// The name of the template: `[a-z][a-z0-9_-]{0,63}`.
        name: String,
        /// The data: a JSON object of at most 64 KiB.
        data: Value,
    },
}

impl fmt::Debug for AppMailContent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AppMailContent::Given { .. } => f.write_str("AppMailContent::Given"),
            AppMailContent::Template { .. } => f.write_str("AppMailContent::Template"),
        }
    }
}

/// One mail of server code: one address, and the content.
#[derive(Clone, PartialEq)]
pub struct AppMailRequest {
    /// The one address that gets the mail.
    pub to: String,
    /// The address of the `Reply-To` header, if any.
    pub reply_to: Option<String>,
    /// The content.
    pub content: AppMailContent,
}

impl fmt::Debug for AppMailRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppMailRequest").field("content", &self.content).finish_non_exhaustive()
    }
}

/// The answer of a mail that the service sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppMailSent {
    /// `smtp` or `capture`.
    pub transport: &'static str,
    /// The SMTP code of the answer, if the transport has one.
    pub code: Option<u16>,
}

/// The answer of a mail that the service did not send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppMailRefusal {
    /// The error code that server code sees (`mail_refused`, `mail_failed`, `not_found`, `rate_limited`, ...).
    pub code: &'static str,
    /// The message that server code sees. It holds no address, subject or text.
    pub message: String,
}

/// The work of one send.
pub type AppMailFuture = Pin<Box<dyn Future<Output = Result<AppMailSent, AppMailRefusal>> + Send + 'static>>;

/// The mail service of server code; the binary gives it (`MailService`).
pub trait AppMail: Send + Sync {
    /// Sends one mail.
    fn send(&self, request: AppMailRequest) -> AppMailFuture;
}

/// A request that passed the checks that need no service: the work that answers it.
pub(crate) type Work = Pin<Box<dyn Future<Output = String> + Send>>;

fn unavailable() -> String {
    unavailable_here("mail needs a server".to_string())
}

fn invalid(message: &str) -> String {
    error_message("invalid_request", message)
}

/// The text field `field`: `None` when it is absent or null, a refusal for any other value. A refusal names the field.
fn optional_text(json: &Value, field: &str) -> Result<Option<String>, String> {
    match json.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(invalid(&format!("{field} is a text"))),
    }
}

/// `text` when it is 1 to `max` bytes, else a refusal that names `field`.
fn sized(field: &str, text: String, min: usize, max: usize) -> Result<String, String> {
    if text.len() < min || text.len() > max {
        let low = if min == 0 { "at most".to_string() } else { format!("{min} to") };
        return Err(invalid(&format!("{field} is {low} {max} bytes")));
    }
    Ok(text)
}

/// A name of a template: `[a-z][a-z0-9_-]{0,63}`.
fn is_template_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    let first_ok = bytes.next().is_some_and(|byte| byte.is_ascii_lowercase());
    first_ok && name.len() <= 64 && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_' || byte == b'-')
}

/// The content of the request: a template with its data, or a subject and a text with an optional HTML part.
fn content(json: &Value) -> Result<AppMailContent, String> {
    let template = optional_text(json, "template")?;
    let subject = optional_text(json, "subject")?;
    let text = optional_text(json, "text")?;
    let html = optional_text(json, "html")?;
    let data = optional_text(json, "data")?;
    if let Some(name) = template {
        if subject.is_some() || text.is_some() || html.is_some() {
            return Err(invalid("a template takes no subject, text or html"));
        }
        if !is_template_name(&name) {
            return Err(invalid("template is a name of 1 to 64 characters: a lower-case letter, then lower-case letters, digits, _ or -"));
        }
        let data = match data {
            None => Value::Object(serde_json::Map::new()),
            Some(text) => {
                let text = sized("data", text, 0, MAX_DATA_BYTES)?;
                ferrobase_json::from_str::<Value>(&text)
                    .ok()
                    .filter(Value::is_object)
                    .ok_or_else(|| invalid("data is a JSON object of well-formed text"))?
            }
        };
        return Ok(AppMailContent::Template { name, data });
    }
    if data.is_some() {
        return Err(invalid("data goes with a template"));
    }
    let (Some(subject), Some(text)) = (subject, text) else {
        return Err(invalid("give a template, or a subject and a text"));
    };
    let subject = sized("subject", subject, 1, MAX_SUBJECT_BYTES)?;
    let text = sized("text", text, 0, MAX_BODY_BYTES)?;
    let html = html.map(|html| sized("html", html, 0, MAX_BODY_BYTES)).transpose()?;
    Ok(AppMailContent::Given { subject, text, html })
}

/// Reads the request `text` of `mail.send` again, and trusts none of it.
fn read(text: &str) -> Result<AppMailRequest, String> {
    let Some(json) = ferrobase_json::from_str::<Value>(text).ok().filter(Value::is_object) else {
        return Err(invalid("a mail request is a JSON object"));
    };
    let to = optional_text(&json, "to")?.ok_or_else(|| invalid("to is required"))?;
    let to = sized("to", to, 1, MAX_ADDRESS_BYTES)?;
    let reply_to = optional_text(&json, "replyTo")?.map(|address| sized("replyTo", address, 1, MAX_ADDRESS_BYTES)).transpose()?;
    Ok(AppMailRequest { to, reply_to, content: content(&json)? })
}

/// The answer of a mail that the service sent.
fn sent_answer(sent: &AppMailSent) -> String {
    json!({ "transport": sent.transport, "code": sent.code }).to_string()
}

/// Checks the request `text` of `mail.send` and gives the work that answers it, or the answer of a refusal.
pub(crate) fn prepare(text: &str, context: &SideContext, taken: Taken) -> Result<Work, String> {
    let Some(mail) = context.mail.clone() else { return Err(unavailable()) };
    let request = read(text)?;
    // A call has as many sends in flight as it has fetches (the same permits, taken when the JS made the request); a send waits on the network, so one past
    // the cap is refused at once, and the parsed request is not parked in Rust outside the memory limit of the call.
    let permit = taken.ok_or_else(|| {
        error_message("limit_exceeded", "a call has too many mails or fetches in flight: wait for one to end before the next mail")
    })?;
    Ok(Box::pin(async move {
        let _held = permit;
        match mail.send(request).await {
            Ok(sent) => sent_answer(&sent),
            Err(refusal) => error_message(refusal.code, &refusal.message),
        }
    }))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// The refusal of the request `request`: its `error.message`; the request must be refused with `invalid_request`.
    fn refusal(request: &Value) -> String {
        let Err(answer) = read(&request.to_string()) else { panic!("the request was accepted: {request}") };
        let answer: Value = serde_json::from_str(&answer).unwrap();
        assert_eq!(answer["error"]["code"], "invalid_request", "{answer}");
        answer["error"]["message"].as_str().unwrap().to_string()
    }

    fn given() -> Value {
        json!({ "to": "a@b.example", "subject": "s", "text": "t" })
    }

    #[test]
    fn a_good_request_is_read_and_each_bad_one_is_refused_with_the_name_of_the_field() {
        let request = read(&given().to_string()).unwrap();
        assert_eq!(request.to, "a@b.example");
        assert_eq!(request.content, AppMailContent::Given { subject: "s".into(), text: "t".into(), html: None });
        let with = |field: &str, value: Value| {
            let mut request = given();
            request[field] = value;
            request
        };
        assert!(refusal(&with("to", json!(5))).contains("to is a text"));
        assert!(refusal(&json!({ "subject": "s", "text": "t" })).contains("to is required"));
        assert!(refusal(&with("replyTo", json!("r".repeat(255)))).contains("replyTo"));
        assert!(refusal(&with("subject", json!(""))).contains("subject"));
        assert!(refusal(&with("text", json!("x".repeat(MAX_BODY_BYTES + 1)))).contains("text"));
        assert!(refusal(&with("html", json!("x".repeat(MAX_BODY_BYTES + 1)))).contains("html"));
        assert!(refusal(&with("data", json!("{}"))).contains("data goes with a template"));
        assert!(refusal(&with("template", json!("t"))).contains("a template takes no"));
        assert!(refusal(&json!({ "to": "a@b.example", "subject": "s" })).contains("a subject and a text"));
        assert!(refusal(&json!({ "to": "a@b.example", "html": "<p>" })).contains("a subject and a text"));
        // The twins: the largest sizes are accepted.
        assert!(read(&with("text", json!("x".repeat(MAX_BODY_BYTES))).to_string()).is_ok());
        assert!(read(&with("replyTo", json!("r".repeat(MAX_ADDRESS_BYTES))).to_string()).is_ok());
    }

    #[test]
    fn data_is_a_json_object_of_at_most_64_kib() {
        let with_data = |data: Value| json!({ "to": "a@b.example", "template": "t", "data": data });
        for not_an_object in ["[1]", "1", "\"x\"", "null", "{", ""] {
            let message = refusal(&with_data(json!(not_an_object)));
            assert!(message.contains("data is a JSON object"), "{not_an_object}: {message}");
        }
        assert!(refusal(&with_data(json!(format!("{{\"k\":\"{}\"}}", "x".repeat(MAX_DATA_BYTES))))).contains("data is at most"));
        assert!(refusal(&with_data(json!(5))).contains("data is a text"));
        assert!(refusal(&json!({ "to": "a@b.example", "template": "Bad Name" })).contains("template"));
        // The twin: an object and no data at all.
        assert!(read(&with_data(json!("{\"a\":[1]}")).to_string()).is_ok());
        let none = read(&json!({ "to": "a@b.example", "template": "t" }).to_string()).unwrap();
        assert_eq!(none.content, AppMailContent::Template { name: "t".into(), data: json!({}) });
    }

    #[test]
    fn debug_prints_no_address_and_no_content() {
        let request = read(&given().to_string()).unwrap();
        let text = format!("{request:?}");
        assert!(!text.contains("a@b.example") && !text.contains("\"s\"") && !text.contains("\"t\""), "{text}");
    }
}
