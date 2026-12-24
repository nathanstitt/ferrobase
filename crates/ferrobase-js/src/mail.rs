//! `mail` of server code (plan 1e-3, Task 8; ruling 17): the side request `mail.send`, which hands one mail to the mail
//! service of the pool.
//!
//! The JS half sends only primitive values in an object with no prototype (`web/mail.js`). This half reads each field
//! again and trusts none: sizes, the one-of rule, the name of a template and the data are checked here, on the bytes
//! that arrived. No address, subject, text or data goes into a log line, an error message or a `Debug` text.
use std::fmt;
use std::future::Future;
use std::pin::Pin;

use bytes::Bytes;
use ferrobase_data::PackageName;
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
/// The hard ceiling of the recipients of one mail (to, cc and bcc), whatever the settings say.
pub const MAX_RECIPIENTS: usize = 500;
/// The hard ceiling of the attachments of one mail.
pub const MAX_ATTACHMENTS: usize = 50;
/// The hard ceiling of the bytes of the attachments of one mail, in all.
pub const MAX_ATTACHMENT_BYTES: u64 = 26_214_400;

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

/// Who sends a mail of server code: the value of its `X-Ferrobase-Origin` header. `Debug` prints the kind only.
#[derive(Clone, PartialEq, Eq)]
pub enum MailOrigin {
    /// The app itself (no caller today: every JS send runs in a package, ruling O1).
    App,
    /// The package of the natives that sent the request (ruling C14), never a name from the text of the request.
    Package(PackageName),
}

impl fmt::Debug for MailOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MailOrigin::App => f.write_str("App"),
            MailOrigin::Package(_) => f.write_str("Package(..)"),
        }
    }
}

/// One recipient: an address and an optional display name. `Debug` prints no value.
#[derive(Clone, PartialEq, Eq)]
pub struct MailRecipient {
    /// The address.
    pub email: String,
    /// The display name.
    pub name: Option<String>,
}

impl fmt::Debug for MailRecipient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MailRecipient").field("name", &self.name.is_some()).finish_non_exhaustive()
    }
}

/// One attachment of bytes. `Debug` prints the length only.
#[derive(Clone, PartialEq, Eq)]
pub struct AppMailAttachment {
    /// The filename.
    pub filename: String,
    /// The content type, `token/token`.
    pub content_type: String,
    /// The bytes: a slice of the request buffer.
    pub bytes: Bytes,
}

impl fmt::Debug for AppMailAttachment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppMailAttachment").field("len", &self.bytes.len()).finish_non_exhaustive()
    }
}

/// One mail of server code: the origin, the recipients, the content and the attachments. `Debug` prints the kind of
/// the origin and the counts only.
#[derive(Clone, PartialEq)]
pub struct AppMailRequest {
    /// Who sends the mail.
    pub origin: MailOrigin,
    /// The `To` recipients: at least one.
    pub to: Vec<MailRecipient>,
    /// The `Cc` recipients.
    pub cc: Vec<MailRecipient>,
    /// The `Bcc` recipients: in the envelope only.
    pub bcc: Vec<MailRecipient>,
    /// The recipient of the `Reply-To` header, if any.
    pub reply_to: Option<MailRecipient>,
    /// A name that replaces the name of `mail.from`.
    pub from_name: Option<String>,
    /// The content.
    pub content: AppMailContent,
    /// The attachments.
    pub attachments: Vec<AppMailAttachment>,
}

impl AppMailRequest {
    /// The number of recipients: to, cc and bcc.
    #[must_use]
    pub fn recipients(&self) -> usize {
        self.to.len().saturating_add(self.cc.len()).saturating_add(self.bcc.len())
    }

    /// The sum of the bytes of the attachments.
    #[must_use]
    pub fn attachment_bytes(&self) -> u64 {
        let length = |attachment: &AppMailAttachment| u64::try_from(attachment.bytes.len()).unwrap_or(u64::MAX);
        self.attachments.iter().fold(0_u64, |sum, attachment| sum.saturating_add(length(attachment)))
    }
}

impl fmt::Debug for AppMailRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppMailRequest")
            .field("origin", &self.origin)
            .field("to", &self.to.len())
            .field("cc", &self.cc.len())
            .field("bcc", &self.bcc.len())
            .field("reply_to", &self.reply_to.is_some())
            .field("from_name", &self.from_name.is_some())
            .field("content", &self.content)
            .field("attachments", &self.attachments.len())
            .finish()
    }
}

/// The answer of a mail that the service sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppMailSent {
    /// `smtp` or `capture`.
    pub transport: &'static str,
    /// The SMTP code of the answer, if the transport has one.
    pub code: Option<u16>,
    /// The number of recipients (to, cc and bcc) of the mail.
    pub recipients: u32,
}

/// The limits of the mail of server code: the values of the settings of the deployment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppMailLimits {
    /// `mail.maxRecipients`: the most recipients (to, cc and bcc) of one mail.
    pub max_recipients: u32,
    /// `mail.maxAttachments`: the most attachments of one mail.
    pub max_attachments: u32,
    /// `mail.maxAttachmentBytes`: the most bytes of the attachments of one mail, in all.
    pub max_attachment_bytes: u64,
    /// `mail.maxMessageBytes`: the most bytes of one encoded message.
    pub max_message_bytes: u64,
    /// `mail.sendsPerMinute`: the most recipients of the mail of server code in one minute.
    pub sends_per_minute: u32,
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

    /// The limits of the settings.
    fn limits(&self) -> AppMailLimits;
}

/// True when no header text may hold `c`: a control character (`char::is_control`, CR and LF too), U+2028, U+2029, a
/// zero-width or bidi mark (U+200B-U+200F, U+FEFF, U+202A-U+202E, U+2066-U+2069, U+061C), the word joiner and the
/// invisible operators (U+2060-U+2064) and the deprecated format characters (U+206A-U+206F). It is a copy of
/// `ferrobase_mail::message::hidden_in_header` (this crate has no lettre); a test of the binary compares the two on
/// every `char`, and `web/mail.js` has the same set.
#[must_use]
pub fn hidden_in_header(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{2028}'
                | '\u{2029}'
                | '\u{200b}'..='\u{200f}'
                | '\u{feff}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}'
                | '\u{061c}'
                | '\u{2060}'..='\u{2064}'
                | '\u{206a}'..='\u{206f}'
        )
}

/// The longest display name (a recipient name, `fromName`) in bytes.
const MAX_NAME_BYTES: usize = 128;
/// The longest filename of an attachment in bytes.
const MAX_FILENAME_BYTES: usize = 255;
/// The longest content type of an attachment in bytes.
const MAX_CONTENT_TYPE_BYTES: usize = 127;
/// The content type of an attachment that names none.
const OCTET_STREAM: &str = "application/octet-stream";
/// The keys of the text of `mail.send`: `op`, `h` and the 11 options. Any other key is refused.
const REQUEST_KEYS: [&str; 13] =
    ["op", "h", "to", "cc", "bcc", "replyTo", "fromName", "subject", "text", "html", "template", "data", "attachments"];

/// The name of the field `field`, with the index `index` of an item of its list.
fn label(field: &str, index: Option<usize>) -> String {
    match index {
        Some(index) => format!("{field}[{index}]"),
        None => field.to_string(),
    }
}

fn limit_exceeded(message: &str) -> String {
    error_message("limit_exceeded", message)
}

/// True when `name` is a display name: 1 to 128 bytes, no `"`, `<` or `>` (the hidden characters are checked first).
fn name_is_valid(name: &str) -> bool {
    (1..=MAX_NAME_BYTES).contains(&name.len()) && !name.contains(['"', '<', '>'])
}

/// True when `name` is a filename: the rule of a name with 1 to 255 bytes, and no `/` or `\`.
fn filename_is_valid(name: &str) -> bool {
    (1..=MAX_FILENAME_BYTES).contains(&name.len()) && !name.contains(['"', '<', '>', '/', '\\'])
}

/// True when `text` is `token/token` (RFC 2045 token characters, ASCII), with no parameters, of at most 127 bytes.
fn content_type_is_valid(text: &str) -> bool {
    let token = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b));
    text.len() <= MAX_CONTENT_TYPE_BYTES && text.split_once('/').is_some_and(|(kind, sub)| token(kind) && token(sub))
}

/// Refuses the header text `text` of the field `field` when it holds a hidden character, or breaks the rule `valid`
/// (whose words `rule` give). The message names the field, never the value.
fn header_text(field: &str, text: &str, valid: fn(&str) -> bool, rule: &str) -> Result<(), String> {
    if text.chars().any(hidden_in_header) {
        return Err(invalid(&format!("{field} holds a line break or a hidden character")));
    }
    if !valid(text) {
        return Err(invalid(&format!("{field} is {rule}")));
    }
    Ok(())
}

/// The recipient `value` of the field `field` (item `index` of its list): an object with a text `email` and a text or
/// null `name`, and no other key.
fn recipient_of(value: &Value, field: &str, index: Option<usize>) -> Result<MailRecipient, String> {
    let Value::Object(object) = value else {
        return Err(invalid(&format!("{} is an object with an email", label(field, index))));
    };
    if object.keys().any(|key| key != "email" && key != "name") {
        return Err(invalid(&format!("{} has a key that is not email or name", label(field, index))));
    }
    let Some(Value::String(email)) = object.get("email") else {
        return Err(invalid(&format!("{}.email is a text", label(field, index))));
    };
    let name = match object.get("name") {
        None | Some(Value::Null) => None,
        Some(Value::String(name)) => Some(name.clone()),
        Some(_) => return Err(invalid(&format!("{}.name is a text or null", label(field, index)))),
    };
    Ok(MailRecipient { email: email.clone(), name })
}

/// The list of recipients of the field `field` (`to`, `cc`, `bcc`): the JSON text of a list of recipients. Empty when
/// it is absent or null.
fn recipient_list(json: &Value, field: &str) -> Result<Vec<MailRecipient>, String> {
    let Some(text) = optional_text(json, field)? else { return Ok(Vec::new()) };
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&text) else {
        return Err(invalid(&format!("{field} is the JSON text of a list of recipients")));
    };
    items.iter().enumerate().map(|(index, item)| recipient_of(item, field, Some(index))).collect()
}

/// One attachment as the text declares it: its bytes are in the buffer of the request.
struct Declared {
    filename: String,
    content_type: Option<String>,
    length: u64,
}

/// The attachment `value`, item `index` of `attachments`: an object with a text `filename`, a text or null
/// `contentType` and a `length` that is a whole number of bytes, and no other key.
fn declared_of(value: &Value, index: usize) -> Result<Declared, String> {
    let field = label("attachments", Some(index));
    let Value::Object(object) = value else { return Err(invalid(&format!("{field} is an object"))) };
    if object.keys().any(|key| key != "filename" && key != "contentType" && key != "length") {
        return Err(invalid(&format!("{field} has a key that is not filename, contentType or length")));
    }
    let Some(Value::String(filename)) = object.get("filename") else {
        return Err(invalid(&format!("{field}.filename is a text")));
    };
    let content_type = match object.get("contentType") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text.clone()),
        Some(_) => return Err(invalid(&format!("{field}.contentType is a text or null"))),
    };
    let Some(length) = object.get("length").and_then(Value::as_u64) else {
        return Err(invalid(&format!("{field}.length is a whole number of bytes")));
    };
    Ok(Declared { filename: filename.clone(), content_type, length })
}

/// The attachment list: the JSON text of a list of attachments, or `None` when it is absent or null.
fn declared_list(json: &Value) -> Result<Option<Vec<Declared>>, String> {
    let Some(text) = optional_text(json, "attachments")? else { return Ok(None) };
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&text) else {
        return Err(invalid("attachments is the JSON text of a list of attachments"));
    };
    items.iter().enumerate().map(|(index, item)| declared_of(item, index)).collect::<Result<Vec<_>, _>>().map(Some)
}

/// Refuses an address of the field `field` that is not 1 to 254 bytes (`invalid_email`, ruling C12). The service
/// checks the rest of each address.
fn address_length(recipient: &MailRecipient, field: &str, index: Option<usize>) -> Result<(), String> {
    if (1..=MAX_ADDRESS_BYTES).contains(&recipient.email.len()) {
        return Ok(());
    }
    Err(error_message("invalid_email", &format!("an address of {} is 1 to {MAX_ADDRESS_BYTES} bytes", label(field, index))))
}

/// The recipients of `to`, `cc` and `bcc`, each with the name of its field and its index.
fn each_recipient<'a>(lists: [(&'a str, &'a [MailRecipient]); 3]) -> impl Iterator<Item = (&'a str, usize, &'a MailRecipient)> {
    lists.into_iter().flat_map(|(field, list)| list.iter().enumerate().map(move |(index, recipient)| (field, index, recipient)))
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
                serde_json::from_str::<Value>(&text)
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

/// Reads the request `text` of `mail.send` of the package `package`, with `bytes`, the buffer of its attachments,
/// again, and trusts none of it. The origin is `package`, never a value of the text.
///
/// The order of the checks: a JSON object; no key but `op`, `h` and the options; each JSON text in its shape; the
/// counts and the declared lengths against the hard ceilings (`limit_exceeded`); at least one `to`; the length of each
/// address (`invalid_email`); no address twice (ruling C3); the header texts; the buffer against the declared lengths.
/// Only then is the buffer sliced, with no copy.
fn read(text: &str, bytes: Option<Bytes>, package: &PackageName) -> Result<AppMailRequest, String> {
    let Some(json) = serde_json::from_str::<Value>(text).ok().filter(Value::is_object) else {
        return Err(invalid("a mail request is a JSON object"));
    };
    if json.as_object().is_some_and(|object| object.keys().any(|key| !REQUEST_KEYS.contains(&key.as_str()))) {
        return Err(invalid("the mail request has a key that is not an option of mail.send"));
    }
    if matches!(json.get("to"), None | Some(Value::Null)) {
        return Err(invalid("to is required"));
    }
    let to = recipient_list(&json, "to")?;
    let cc = recipient_list(&json, "cc")?;
    let bcc = recipient_list(&json, "bcc")?;
    let reply_to = match optional_text(&json, "replyTo")? {
        None => None,
        Some(text) => {
            let value = serde_json::from_str::<Value>(&text).map_err(|_| invalid("replyTo is the JSON text of a recipient"))?;
            Some(recipient_of(&value, "replyTo", None)?)
        }
    };
    let from_name = optional_text(&json, "fromName")?;
    let content = content(&json)?;
    let declared = declared_list(&json)?;

    let count = to.len().saturating_add(cc.len()).saturating_add(bcc.len());
    if count > MAX_RECIPIENTS {
        return Err(limit_exceeded(&format!("a mail has at most {MAX_RECIPIENTS} recipients: to, cc and bcc")));
    }
    let list = declared.as_deref().unwrap_or_default();
    if list.len() > MAX_ATTACHMENTS {
        return Err(limit_exceeded(&format!("a mail has at most {MAX_ATTACHMENTS} attachments")));
    }
    let mut sum: u64 = 0;
    for attachment in list {
        sum = sum.checked_add(attachment.length).ok_or_else(|| invalid("the declared lengths of attachments add up past any size"))?;
    }
    if sum > MAX_ATTACHMENT_BYTES {
        return Err(limit_exceeded(&format!("the attachments of a mail are at most {MAX_ATTACHMENT_BYTES} bytes in all")));
    }
    if to.is_empty() {
        return Err(invalid("to has no recipient: a mail needs at least one"));
    }

    let lists = [("to", to.as_slice()), ("cc", cc.as_slice()), ("bcc", bcc.as_slice())];
    for (field, index, recipient) in each_recipient(lists) {
        address_length(recipient, field, Some(index))?;
    }
    if let Some(recipient) = &reply_to {
        address_length(recipient, "replyTo", None)?;
    }
    let mut seen = std::collections::HashSet::with_capacity(count);
    for (field, index, recipient) in each_recipient(lists) {
        if !seen.insert(recipient.email.to_ascii_lowercase()) {
            return Err(invalid(&format!("{} is an address that is already a recipient of the mail", label(field, Some(index)))));
        }
    }

    let name_rule = "a name of 1 to 128 bytes with no \", < or >";
    let named = each_recipient(lists).map(|(field, index, recipient)| (label(field, Some(index)), recipient));
    for (field, recipient) in named.chain(reply_to.iter().map(|recipient| ("replyTo".to_string(), recipient))) {
        if let Some(name) = &recipient.name {
            header_text(&format!("{field}.name"), name, name_is_valid, name_rule)?;
        }
    }
    if let Some(name) = &from_name {
        header_text("fromName", name, name_is_valid, name_rule)?;
    }
    for (index, attachment) in list.iter().enumerate() {
        let field = label("attachments", Some(index));
        let rule = "a filename of 1 to 255 bytes with no \", <, >, / or \\";
        header_text(&format!("{field}.filename"), &attachment.filename, filename_is_valid, rule)?;
        if let Some(content_type) = &attachment.content_type {
            let rule = "a content type token/token of at most 127 bytes, with no parameters";
            header_text(&format!("{field}.contentType"), content_type, content_type_is_valid, rule)?;
        }
    }
    if let AppMailContent::Given { subject, .. } = &content
        && subject.chars().any(hidden_in_header)
    {
        return Err(invalid("subject holds a line break or a hidden character"));
    }

    let attachments = slices(declared, bytes, sum)?;
    Ok(AppMailRequest { origin: MailOrigin::Package(package.clone()), to, cc, bcc, reply_to, from_name, content, attachments })
}

/// The attachments of `declared`, each a slice of `bytes` (no copy). The buffer must be exactly the `sum` of the
/// declared lengths; a buffer with no attachment list is refused, never ignored.
fn slices(declared: Option<Vec<Declared>>, bytes: Option<Bytes>, sum: u64) -> Result<Vec<AppMailAttachment>, String> {
    let Some(list) = declared else {
        return match bytes {
            Some(_) => Err(invalid("a mail request with a buffer needs an attachment list")),
            None => Ok(Vec::new()),
        };
    };
    let buffer = bytes.unwrap_or_default();
    let mismatch = || invalid("the buffer does not match the declared lengths of attachments");
    if u64::try_from(buffer.len()).ok() != Some(sum) {
        return Err(mismatch());
    }
    let mut start = 0_usize;
    list.into_iter()
        .map(|attachment| {
            let length = usize::try_from(attachment.length).map_err(|_| mismatch())?;
            let end = start.checked_add(length).filter(|end| *end <= buffer.len()).ok_or_else(mismatch)?;
            let bytes = buffer.slice(start..end);
            start = end;
            let content_type = attachment.content_type.unwrap_or_else(|| OCTET_STREAM.to_string());
            Ok(AppMailAttachment { filename: attachment.filename, content_type, bytes })
        })
        .collect()
}

/// The answer of `mail.limits`: the five limits of the settings of the mail service, or `unavailable_here` when the
/// call has no mail service. The request text holds nothing that this reads.
pub(crate) fn limits_answer(context: &SideContext) -> String {
    let Some(mail) = context.mail.as_ref() else { return unavailable() };
    let limits = mail.limits();
    json!({
        "maxRecipients": limits.max_recipients,
        "maxAttachments": limits.max_attachments,
        "maxAttachmentBytes": limits.max_attachment_bytes,
        "maxMessageBytes": limits.max_message_bytes,
        "sendsPerMinute": limits.sends_per_minute,
    })
    .to_string()
}

/// The answer of a mail that the service sent.
fn sent_answer(sent: &AppMailSent) -> String {
    json!({ "transport": sent.transport, "code": sent.code, "recipients": sent.recipients }).to_string()
}

/// Checks the request `text` of `mail.send` of the package `package` (the package of the natives that sent it, ruling
/// C14) and gives the work that answers it, or the answer of a refusal. `bytes` is the buffer of the request.
pub(crate) fn prepare(
    text: &str,
    bytes: Option<Bytes>,
    package: &PackageName,
    context: &SideContext,
    taken: Taken,
) -> Result<Work, String> {
    let Some(mail) = context.mail.clone() else { return Err(unavailable()) };
    let request = read(text, bytes, package)?;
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

    fn demo() -> PackageName {
        PackageName::parse("demo").unwrap()
    }

    /// The text of the request `fields` as the JS half sends it: the lists and the objects of `to`, `cc`, `bcc`,
    /// `replyTo` and `attachments` become their JSON texts. A value of another kind stays as it is.
    fn wire(fields: &Value) -> String {
        let mut request = fields.clone();
        for key in ["to", "cc", "bcc", "replyTo", "attachments"] {
            if let Some(value) = request.get(key)
                && (value.is_array() || value.is_object())
            {
                request[key] = Value::String(value.to_string());
            }
        }
        request.to_string()
    }

    /// The read of `fields` with the buffer `bytes`, as the package `demo` sent them.
    fn read_with(fields: &Value, bytes: Option<&[u8]>) -> Result<AppMailRequest, String> {
        super::read(&wire(fields), bytes.map(Bytes::copy_from_slice), &demo())
    }

    /// The read of `fields` with no buffer.
    fn read(fields: &Value) -> Result<AppMailRequest, String> {
        read_with(fields, None)
    }

    /// The code and the message of the refusal of `fields` with the buffer `bytes`.
    fn refused_with(fields: &Value, bytes: Option<&[u8]>) -> (String, String) {
        let Err(answer) = read_with(fields, bytes) else { panic!("the request was accepted: {fields}") };
        let answer: Value = serde_json::from_str(&answer).unwrap();
        (answer["error"]["code"].as_str().unwrap().to_string(), answer["error"]["message"].as_str().unwrap().to_string())
    }

    /// The message of the refusal of `fields`; the request must be refused with `invalid_request`.
    fn refusal(fields: &Value) -> String {
        let (code, message) = refused_with(fields, None);
        assert_eq!(code, "invalid_request", "{fields}: {message}");
        message
    }

    /// The message of the refusal of `fields` with `bytes`; the request must be refused with `code`.
    fn refusal_of(code: &str, fields: &Value, bytes: Option<&[u8]>) -> String {
        let (got, message) = refused_with(fields, bytes);
        assert_eq!(got, code, "{fields}: {message}");
        message
    }

    fn one(email: &str) -> Value {
        json!([{ "email": email, "name": null }])
    }

    fn given() -> Value {
        json!({ "op": "mail.send", "h": 1, "to": one("a@b.example"), "subject": "s", "text": "t" })
    }

    fn with(field: &str, value: Value) -> Value {
        let mut request = given();
        request[field] = value;
        request
    }

    /// A request with each header text: names, a fromName, a replyTo with a name and one attachment.
    fn full() -> Value {
        json!({
            "op": "mail.send",
            "h": 1,
            "to": [{ "email": "a@b.example", "name": "Ann" }],
            "cc": [{ "email": "c@b.example", "name": "Cat" }],
            "bcc": [{ "email": "d@b.example", "name": "Dee" }],
            "replyTo": { "email": "r@b.example", "name": "Rae" },
            "fromName": "Shop",
            "subject": "s",
            "text": "t",
            "attachments": [{ "filename": "a.txt", "contentType": "text/plain", "length": 0 }],
        })
    }

    #[test]
    fn a_good_request_is_read_and_each_bad_one_is_refused_with_the_name_of_the_field() {
        let request = read(&given()).unwrap();
        assert_eq!(request.to, vec![MailRecipient { email: "a@b.example".into(), name: None }]);
        assert_eq!((&request.origin, request.recipients()), (&MailOrigin::Package(demo()), 1));
        assert_eq!(request.content, AppMailContent::Given { subject: "s".into(), text: "t".into(), html: None });
        assert!(refusal(&with("to", json!(5))).contains("to is a text"));
        assert!(refusal(&json!({ "subject": "s", "text": "t" })).contains("to is required"));
        assert!(refusal(&with("to", json!("not json"))).contains("to is the JSON text of a list"));
        assert!(refusal(&with("to", json!({ "email": "a@b.example" }))).contains("to is the JSON text of a list"));
        assert!(refusal(&with("to", json!([5]))).contains("to[0]"));
        assert!(refusal(&with("to", json!([{ "email": 5 }]))).contains("to[0].email"));
        assert!(refusal(&with("to", json!([{ "email": "a@b.example", "name": 5 }]))).contains("to[0].name"));
        assert!(refusal(&with("replyTo", json!([]))).contains("replyTo"));
        assert!(refusal(&with("fromName", json!(5))).contains("fromName"));
        assert!(refusal(&with("attachments", json!({}))).contains("attachments"));
        assert!(refusal(&with("attachments", json!([{ "length": 0 }]))).contains("attachments[0].filename"));
        assert_eq!(
            refusal_of("invalid_email", &with("replyTo", json!({ "email": "r".repeat(255) })), None),
            "an address of replyTo is 1 to 254 bytes"
        );
        assert!(refusal(&with("subject", json!(""))).contains("subject"));
        assert!(refusal(&with("text", json!("x".repeat(MAX_BODY_BYTES + 1)))).contains("text"));
        assert!(refusal(&with("html", json!("x".repeat(MAX_BODY_BYTES + 1)))).contains("html"));
        assert!(refusal(&with("data", json!("{}"))).contains("data goes with a template"));
        assert!(refusal(&with("template", json!("t"))).contains("a template takes no"));
        assert!(refusal(&json!({ "to": one("a@b.example"), "subject": "s" })).contains("a subject and a text"));
        assert!(refusal(&json!({ "to": one("a@b.example"), "html": "<p>" })).contains("a subject and a text"));
        // The twins: the largest sizes are accepted.
        assert!(read(&with("text", json!("x".repeat(MAX_BODY_BYTES)))).is_ok());
        assert!(read(&with("replyTo", json!({ "email": "r".repeat(MAX_ADDRESS_BYTES), "name": null }))).is_ok());
    }

    #[test]
    fn data_is_a_json_object_of_at_most_64_kib() {
        let with_data = |data: Value| json!({ "to": one("a@b.example"), "template": "t", "data": data });
        for not_an_object in ["[1]", "1", "\"x\"", "null", "{", ""] {
            let message = refusal(&with_data(json!(not_an_object)));
            assert!(message.contains("data is a JSON object"), "{not_an_object}: {message}");
        }
        assert!(refusal(&with_data(json!(format!("{{\"k\":\"{}\"}}", "x".repeat(MAX_DATA_BYTES))))).contains("data is at most"));
        assert!(refusal(&with_data(json!(5))).contains("data is a text"));
        assert!(refusal(&json!({ "to": one("a@b.example"), "template": "Bad Name" })).contains("template"));
        // The twin: an object and no data at all.
        assert!(read(&with_data(json!("{\"a\":[1]}"))).is_ok());
        let none = read(&json!({ "to": one("a@b.example"), "template": "t" })).unwrap();
        assert_eq!(none.content, AppMailContent::Template { name: "t".into(), data: json!({}) });
    }

    #[test]
    fn a_good_request_of_the_new_shape_is_read() {
        let request = json!({
            "op": "mail.send",
            "h": 1,
            "to": [{ "email": "a@b.example", "name": null }, { "email": "c@b.example", "name": "Cat" }],
            "cc": [{ "email": "d@b.example", "name": "Dee" }],
            "bcc": [{ "email": "e@b.example", "name": null }],
            "replyTo": { "email": "r@b.example", "name": "Rae" },
            "fromName": "Shop",
            "subject": "s",
            "text": "t",
            "html": null,
            "template": null,
            "data": null,
            "attachments": [
                { "filename": "a.txt", "contentType": "text/plain", "length": 3 },
                { "filename": "empty.bin", "contentType": "application/x-empty", "length": 0 },
            ],
        });
        let read = read_with(&request, Some(b"abc")).unwrap();
        let named = |email: &str, name: Option<&str>| MailRecipient { email: email.into(), name: name.map(str::to_string) };
        assert_eq!(read.origin, MailOrigin::Package(demo()));
        assert_eq!(read.to, vec![named("a@b.example", None), named("c@b.example", Some("Cat"))]);
        assert_eq!(read.cc, vec![named("d@b.example", Some("Dee"))]);
        assert_eq!(read.bcc, vec![named("e@b.example", None)]);
        assert_eq!(read.reply_to, Some(named("r@b.example", Some("Rae"))));
        assert_eq!(read.from_name.as_deref(), Some("Shop"));
        assert_eq!(read.content, AppMailContent::Given { subject: "s".into(), text: "t".into(), html: None });
        assert_eq!(read.attachments.len(), 2);
        assert_eq!((read.attachments[0].filename.as_str(), read.attachments[0].content_type.as_str()), ("a.txt", "text/plain"));
        assert_eq!(read.attachments[0].bytes, Bytes::from_static(b"abc"));
        assert_eq!(
            (read.attachments[1].filename.as_str(), read.attachments[1].content_type.as_str()),
            ("empty.bin", "application/x-empty")
        );
        assert!(read.attachments[1].bytes.is_empty());
        assert_eq!((read.recipients(), read.attachment_bytes()), (4, 3));
        // Two parts of one buffer, in the order of the list.
        let mut split = request.clone();
        split["attachments"] = json!([{ "filename": "a", "length": 2 }, { "filename": "b", "length": 1 }]);
        let split = read_with(&split, Some(b"abc")).unwrap();
        assert_eq!((split.attachments[0].bytes.as_ref(), split.attachments[1].bytes.as_ref()), (&b"ab"[..], &b"c"[..]));
    }

    #[test]
    fn each_header_text_with_a_hidden_character_is_refused() {
        assert!(read(&full()).is_ok(), "the twin with no hidden character is read");
        let places = [
            ("subject", "/subject"),
            ("fromName", "/fromName"),
            ("to[0].name", "/to/0/name"),
            ("cc[0].name", "/cc/0/name"),
            ("bcc[0].name", "/bcc/0/name"),
            ("replyTo.name", "/replyTo/name"),
            ("attachments[0].filename", "/attachments/0/filename"),
            ("attachments[0].contentType", "/attachments/0/contentType"),
        ];
        for hidden in ['\r', '\n', '\u{2028}', '\u{200b}', '\u{202e}', '\u{7}'] {
            for (label, pointer) in places {
                let mut request = full();
                *request.pointer_mut(pointer).unwrap() = json!(format!("mk{hidden}x"));
                let message = refusal(&request);
                assert!(message.starts_with(label), "{label} {hidden:?}: {message}");
                assert!(!message.contains("mk"), "the message holds no value: {message}");
            }
        }
    }

    #[test]
    fn the_buffer_must_match_the_declared_lengths() {
        let with_lengths = |lengths: &[Value]| {
            let list: Vec<Value> = lengths.iter().map(|length| json!({ "filename": "f", "length": length })).collect();
            with("attachments", Value::Array(list))
        };
        let cases: [(&[Value], Option<&[u8]>); 8] = [
            (&[json!(4)], Some(b"abc")),
            (&[json!(3)], Some(b"abcd")),
            (&[json!(3)], None),
            (&[json!(-1)], Some(b"abc")),
            (&[json!(1.5)], Some(b"abc")),
            (&[json!("3")], Some(b"abc")),
            (&[json!(u64::MAX), json!(1)], None),
            (&[json!(1), json!(1)], Some(b"abc")),
        ];
        for (lengths, bytes) in cases {
            let message = refusal_of("invalid_request", &with_lengths(lengths), bytes);
            assert!(message.contains("attachments"), "{lengths:?}: {message}");
        }
        // A buffer with no list.
        refusal_of("invalid_request", &given(), Some(b"abc"));
        // The twins.
        assert!(read_with(&with_lengths(&[json!(3)]), Some(b"abc")).is_ok());
        assert!(read_with(&with_lengths(&[json!(0)]), None).is_ok());
        assert!(read_with(&with_lengths(&[]), None).is_ok());
    }

    #[test]
    fn the_hard_ceilings() {
        let many = |count: usize| (0..count).map(|i| json!({ "email": format!("r{i}@b.example"), "name": null })).collect::<Vec<_>>();
        // `to` has one recipient: 499 more is 500 in all.
        refusal_of("limit_exceeded", &with("cc", Value::Array(many(500))), None);
        assert!(read(&with("cc", Value::Array(many(499)))).is_ok());
        let empty = |count: usize| Value::Array(vec![json!({ "filename": "f", "length": 0 }); count]);
        refusal_of("limit_exceeded", &with("attachments", empty(51)), None);
        assert!(read(&with("attachments", empty(50))).is_ok());
        // Over the ceiling with no buffer: the ceiling refuses first, before any slice.
        let declared = |length: u64| with("attachments", json!([{ "filename": "f", "length": length }]));
        refusal_of("limit_exceeded", &declared(MAX_ATTACHMENT_BYTES + 1), None);
        let all = vec![0_u8; usize::try_from(MAX_ATTACHMENT_BYTES).unwrap()];
        assert!(read_with(&declared(MAX_ATTACHMENT_BYTES), Some(&all)).is_ok());
        assert_eq!((MAX_RECIPIENTS, MAX_ATTACHMENTS, MAX_ATTACHMENT_BYTES), (500, 50, 26_214_400));
    }

    #[test]
    fn an_address_fault_is_invalid_email() {
        assert_eq!(refusal_of("invalid_email", &with("to", one("")), None), "an address of to[0] is 1 to 254 bytes");
        let long = "a".repeat(MAX_ADDRESS_BYTES + 1);
        assert_eq!(refusal_of("invalid_email", &with("cc", one(&long)), None), "an address of cc[0] is 1 to 254 bytes");
        assert!(read(&with("cc", one(&"a".repeat(MAX_ADDRESS_BYTES)))).is_ok(), "the twin of 254 bytes");
    }

    #[test]
    fn a_duplicate_address_in_another_case_is_refused() {
        let mut request = with("to", one("Ann@B.example"));
        request["bcc"] = one("ann@b.example");
        let message = refusal(&request);
        assert!(message.contains("bcc[0]") && !message.contains("ann"), "{message}");
        request["bcc"] = one("anne@b.example");
        assert!(read(&request).is_ok(), "the twin: another address");
    }

    #[test]
    fn zero_to_is_refused() {
        let mut request = with("to", json!("[]"));
        request["cc"] = one("c@b.example");
        assert!(refusal(&request).contains("to"));
    }

    #[test]
    fn a_missing_content_type_is_octet_stream() {
        let request = with("attachments", json!([{ "filename": "f", "length": 0 }, { "filename": "g", "contentType": null, "length": 0 }]));
        let read = read(&request).unwrap();
        let types: Vec<&str> = read.attachments.iter().map(|attachment| attachment.content_type.as_str()).collect();
        assert_eq!(types, ["application/octet-stream", "application/octet-stream"]);
    }

    #[test]
    fn an_unknown_key_is_refused() {
        for key in ["origin", "from", "headers"] {
            refusal(&with(key, json!("x")));
        }
        refusal(&with("to", json!([{ "email": "a@b.example", "extra": 1 }])));
        refusal(&with("replyTo", json!({ "email": "a@b.example", "extra": 1 })));
        refusal(&with("attachments", json!([{ "filename": "f", "length": 0, "extra": 1 }])));
        assert!(read(&given()).is_ok(), "the twin with only known keys");
    }

    #[test]
    fn the_answer_has_the_recipients() {
        let answer = sent_answer(&AppMailSent { transport: "capture", code: None, recipients: 3 });
        assert_eq!(serde_json::from_str::<Value>(&answer).unwrap(), json!({ "transport": "capture", "code": null, "recipients": 3 }));
    }

    #[test]
    fn debug_prints_no_address_and_no_content() {
        let request = read(&full()).unwrap();
        let text = format!("{request:?}");
        for value in ["a@b.example", "\"s\"", "\"t\"", "Cat", "Shop", "a.txt", "text/plain"] {
            assert!(!text.contains(value), "{value}: {text}");
        }
        // Each new type, with a marker value in each field: counts and kinds only.
        let marker = |field: &str| format!("mk-{field}");
        let recipient = MailRecipient { email: marker("email"), name: Some(marker("name")) };
        let attachment =
            AppMailAttachment { filename: marker("file"), content_type: marker("type"), bytes: Bytes::from(marker("bytes").into_bytes()) };
        let full = AppMailRequest {
            origin: MailOrigin::Package(PackageName::parse("mkpackage").unwrap()),
            to: vec![recipient.clone()],
            cc: vec![recipient.clone()],
            bcc: vec![recipient.clone()],
            reply_to: Some(recipient.clone()),
            from_name: Some(marker("from")),
            content: AppMailContent::Given { subject: marker("subject"), text: marker("text"), html: None },
            attachments: vec![attachment.clone()],
        };
        for text in [format!("{full:?}"), format!("{recipient:?}"), format!("{attachment:?}"), format!("{:?}", full.origin)] {
            assert!(!text.contains("mk"), "{text}");
        }
        assert_eq!((full.recipients(), full.attachment_bytes()), (3, 8));
    }
}
