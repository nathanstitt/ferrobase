//! The message builder: one mail to one or more addresses, with our own check of each header value.

use std::str::FromStr;

use bytes::Bytes;
use lettre::Address;
use lettre::address::Envelope;
use lettre::message::header::{ContentType, HeaderName, HeaderValue};
use lettre::message::{Attachment as LettreAttachment, Mailbox, MessageBuilder, MultiPart, SinglePart};

/// The longest address (RFC 5321).
pub const MAX_ADDRESS_BYTES: usize = 254;
const MAX_NAME_BYTES: usize = 128;
const MAX_FILENAME_BYTES: usize = 255;
const MAX_CONTENT_TYPE_BYTES: usize = 127;
const MAX_PACKAGE_NAME_BYTES: usize = 32;
const MAX_SUBJECT_BYTES: usize = 512;
const MAX_PART_BYTES: usize = 1024 * 1024;

// `new_from_ascii_str` panics on a bad name: in a `const` the check runs at compile time, so no send can panic.
/// The name of the header that marks a mail of server code as sent by a program (RFC 3834).
pub const AUTO_SUBMITTED_HEADER: &str = "Auto-Submitted";
/// The value of `Auto-Submitted` on each mail of server code.
pub const AUTO_SUBMITTED_VALUE: &str = "auto-generated";
/// The name of the header that names the sender of a mail of server code: `app` or `package/<name>`.
pub const ORIGIN_HEADER: &str = "X-Ferrobase-Origin";

const AUTO_SUBMITTED: HeaderName = HeaderName::new_from_ascii_str(AUTO_SUBMITTED_HEADER);
const ORIGIN: HeaderName = HeaderName::new_from_ascii_str(ORIGIN_HEADER);

/// Why a message was not built. The text holds no value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MessageError {
    /// The text is not one valid address.
    #[error("an address is not one valid address")]
    Address,
    /// A display name holds a character that a header cannot hold.
    #[error("a name holds a character that a mail header cannot hold")]
    Name,
    /// The subject is not one line of 1 to 512 bytes.
    #[error("the subject is not one line of 1 to 512 bytes")]
    Subject,
    /// The text or the HTML is over 1 MiB.
    #[error("the text or the HTML is over 1 MiB")]
    TooLarge,
    /// The message cannot be built.
    #[error("the message cannot be built")]
    Build,
    /// An attachment has a filename or a content type that a header cannot hold.
    #[error("an attachment has a filename or a content type that a mail header cannot hold")]
    Attachment,
    /// The origin is not a package name.
    #[error("the origin of the mail is not a package name")]
    Origin,
    /// The mail has no `to` address.
    #[error("a mail needs at least one to address")]
    NoRecipient,
}

/// One bare address (`user@domain`): no name, no list, no other text.
///
/// # Errors
/// `Address` when the text is not exactly one valid address.
pub fn parse_address(text: &str) -> Result<Address, MessageError> {
    if text.is_empty() || text.len() > MAX_ADDRESS_BYTES {
        return Err(MessageError::Address);
    }
    // `is_whitespace` covers the line breaks U+0085, U+2028 and U+2029; `is_control` covers U+0000 to U+001F and U+007F.
    // ASCII only (no SMTPUTF8): an IDN domain is given in punycode, and no zero-width or bidi character can get in.
    let refused = |c: char| !c.is_ascii() || c.is_control() || c.is_whitespace() || "<>,;\"()".contains(c);
    if text.chars().any(refused) {
        return Err(MessageError::Address);
    }
    // The whole text goes to `Address::from_str`: `Mailbox::from_str` could drop text after the first address (fact F10).
    Address::from_str(text).map_err(|_| MessageError::Address)
}

/// A bare address, or `Name <user@domain>` (the form of `mail.from`).
///
/// # Errors
/// `Name` when the name is not valid; `Address` when the address is not valid.
pub fn parse_mailbox(text: &str) -> Result<Mailbox, MessageError> {
    let Some(split) = text.strip_suffix('>').and_then(|head| head.find(" <").map(|at| (head, at))) else {
        return Ok(Mailbox::new(None, parse_address(text)?));
    };
    let (head, at) = split;
    let name = &head[..at];
    if !name_is_valid(name) {
        return Err(MessageError::Name);
    }
    let address = parse_address(&head[at + 2..])?;
    Ok(Mailbox::new(Some(name.to_owned()), address))
}

/// A character that a header text must not hold: a control character, a line or paragraph separator, a zero-width
/// character, a bidi control or mark, or an invisible format character (these hide or reorder text). The subject check
/// of the templates shares it; the Rust read of `ferrobase-js` keeps a copy that a test compares with it.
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

/// True when `name` (a display name or a `fromName`) is 1 to 128 bytes with no hidden character and no `"`, `<` or `>`.
pub fn name_is_valid(name: &str) -> bool {
    (1..=MAX_NAME_BYTES).contains(&name.len()) && !name.chars().any(|c| hidden_in_header(c) || matches!(c, '"' | '<' | '>'))
}

/// True when `name` is an attachment filename: 1 to 255 bytes, no hidden character, no `"`, `<`, `>`, `/` or `\`.
pub fn filename_is_valid(name: &str) -> bool {
    (1..=MAX_FILENAME_BYTES).contains(&name.len())
        && !name.chars().any(|c| hidden_in_header(c) || matches!(c, '"' | '<' | '>' | '/' | '\\'))
}

/// True when `text` is `token/token` (RFC 2045 token characters, ASCII), with no parameters, of at most 127 bytes.
pub fn content_type_is_valid(text: &str) -> bool {
    let token = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b));
    text.len() <= MAX_CONTENT_TYPE_BYTES && text.split_once('/').is_some_and(|(kind, sub)| token(kind) && token(sub))
}

/// The package grammar `^[a-z][a-z0-9]{0,31}$`.
fn package_name_is_valid(name: &str) -> bool {
    let mut bytes = name.bytes();
    name.len() <= MAX_PACKAGE_NAME_BYTES
        && bytes.next().is_some_and(|b| b.is_ascii_lowercase())
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// True when `subject` is one line of 1 to 512 bytes with no hidden or control character. Server code is checked with it
/// on each transport, so a capture mail and an SMTP mail refuse the same subjects.
pub fn subject_is_valid(subject: &str) -> bool {
    (1..=MAX_SUBJECT_BYTES).contains(&subject.len()) && !subject.chars().any(hidden_in_header)
}

/// An address that `lettre` built without our checks (`Address::new`, `from_str`) goes through them again.
fn recheck(address: &Address) -> Result<(), MessageError> {
    parse_address(address.as_ref()).map(|_| ())
}

/// 16 random bytes for the Message-ID of `build`; `None` when the system has no random source.
pub fn random_id() -> Option<[u8; 16]> {
    let mut id = [0u8; 16];
    getrandom::fill(&mut id).ok()?;
    Some(id)
}

fn hex(bytes: &[u8; 16]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The From and the default Reply-To of each mail of a deployment.
#[derive(Clone)]
pub struct Sender {
    from: Mailbox,
    reply_to: Option<Address>,
    id_domain: String,
}

impl std::fmt::Debug for Sender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sender").field("id_domain", &self.id_domain).finish_non_exhaustive()
    }
}

impl Sender {
    /// A sender from the text of `mail.from` and the optional default Reply-To.
    ///
    /// # Errors
    /// The error of `parse_mailbox` or of `parse_address`.
    pub fn new(from: &str, reply_to: Option<&str>) -> Result<Sender, MessageError> {
        let from = parse_mailbox(from)?;
        let reply_to = reply_to.map(parse_address).transpose()?;
        let id_domain = from.email.domain().to_owned();
        Ok(Sender { from, reply_to, id_domain })
    }

    /// The domain of the From address, for the Message-ID.
    pub fn id_domain(&self) -> &str {
        &self.id_domain
    }

    /// The From address: the sender of the envelope.
    pub fn from_address(&self) -> &Address {
        &self.from.email
    }
}

/// One recipient: an address and an optional display name.
#[derive(Clone)]
pub struct Recipient {
    /// The address.
    pub address: Address,
    /// The display name, written as an encoded word when it is not ASCII.
    pub name: Option<String>,
}

impl Recipient {
    fn mailbox(&self) -> Mailbox {
        Mailbox::new(self.name.clone(), self.address.clone())
    }
}

impl std::fmt::Debug for Recipient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Recipient").field("name", &self.name.is_some()).finish_non_exhaustive()
    }
}

/// One attachment of bytes.
#[derive(Clone)]
pub struct Attachment {
    /// The filename of the Content-Disposition (RFC 2231 when it is not ASCII).
    pub filename: String,
    /// The content type, `token/token`.
    pub content_type: String,
    /// The bytes.
    pub bytes: Bytes,
}

impl std::fmt::Debug for Attachment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Attachment").field("len", &self.bytes.len()).finish_non_exhaustive()
    }
}

/// Who sent a mail of server code: the value of `X-Ferrobase-Origin`.
#[derive(Clone, PartialEq, Eq)]
pub enum MailOrigin {
    /// The app itself (no caller today: every JS send has a package).
    App,
    /// A package, by its name.
    Package(String),
}

impl MailOrigin {
    /// `app` or `package/<name>`.
    ///
    /// # Errors
    /// `Origin` when the name is not a package name.
    pub fn header_value(&self) -> Result<String, MessageError> {
        match self {
            MailOrigin::App => Ok("app".to_owned()),
            MailOrigin::Package(name) if package_name_is_valid(name) => Ok(format!("package/{name}")),
            MailOrigin::Package(_) => Err(MessageError::Origin),
        }
    }
}

impl std::fmt::Debug for MailOrigin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MailOrigin::App => f.write_str("App"),
            MailOrigin::Package(_) => f.write_str("Package(..)"),
        }
    }
}

/// One mail: the recipients, the texts, the attachments and the origin.
#[derive(Clone)]
pub struct OutgoingMail {
    /// The To recipients: at least one.
    pub to: Vec<Recipient>,
    /// The Cc recipients.
    pub cc: Vec<Recipient>,
    /// The Bcc recipients: in the envelope only, never in a header.
    pub bcc: Vec<Recipient>,
    /// A Reply-To that replaces the default of the sender.
    pub reply_to: Option<Recipient>,
    /// A name that replaces the name of the sender; the address does not change.
    pub from_name: Option<String>,
    /// The subject: one line.
    pub subject: String,
    /// The plain text part.
    pub text: String,
    /// The optional HTML part.
    pub html: Option<String>,
    /// The attachments; with one or more the body is `multipart/mixed`.
    pub attachments: Vec<Attachment>,
    /// The origin of a mail of server code; `Some` adds `Auto-Submitted` and `X-Ferrobase-Origin`.
    pub origin: Option<MailOrigin>,
}

impl OutgoingMail {
    /// A mail to one address with no name, no cc, bcc, attachment or fromName, and no origin.
    pub fn single(to: Address, reply_to: Option<Address>, subject: String, text: String, html: Option<String>) -> OutgoingMail {
        OutgoingMail {
            to: vec![Recipient { address: to, name: None }],
            cc: Vec::new(),
            bcc: Vec::new(),
            reply_to: reply_to.map(|address| Recipient { address, name: None }),
            from_name: None,
            subject,
            text,
            html,
            attachments: Vec::new(),
            origin: None,
        }
    }
}

impl std::fmt::Debug for OutgoingMail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutgoingMail")
            .field("to", &self.to.len())
            .field("cc", &self.cc.len())
            .field("bcc", &self.bcc.len())
            .field("reply_to", &self.reply_to.is_some())
            .field("from_name", &self.from_name.is_some())
            .field("html", &self.html.is_some())
            .field("attachments", &self.attachments.len())
            .field("origin", &self.origin.is_some())
            .finish_non_exhaustive()
    }
}

/// Every value of `mail` that reaches a header or the envelope, checked in the order of the plan: the `to` count, the
/// subject, the part sizes, each address, then each name, each attachment and the origin. Returns the origin value.
fn check(mail: &OutgoingMail) -> Result<Option<String>, MessageError> {
    if mail.to.is_empty() {
        return Err(MessageError::NoRecipient);
    }
    if !subject_is_valid(&mail.subject) {
        return Err(MessageError::Subject);
    }
    let html_len = mail.html.as_ref().map_or(0, String::len);
    if mail.text.len() > MAX_PART_BYTES || html_len > MAX_PART_BYTES {
        return Err(MessageError::TooLarge);
    }
    let recipients = || mail.to.iter().chain(&mail.cc).chain(&mail.bcc).chain(&mail.reply_to);
    // The fields of `OutgoingMail` are public: a caller can set an address that skipped `parse_address`.
    for recipient in recipients() {
        recheck(&recipient.address)?;
    }
    let names = recipients().filter_map(|recipient| recipient.name.as_deref()).chain(mail.from_name.as_deref());
    for name in names {
        if !name_is_valid(name) {
            return Err(MessageError::Name);
        }
    }
    for attachment in &mail.attachments {
        if !filename_is_valid(&attachment.filename) || !content_type_is_valid(&attachment.content_type) {
            return Err(MessageError::Attachment);
        }
    }
    mail.origin.as_ref().map(MailOrigin::header_value).transpose()
}

/// The body: the text (and the HTML) as before, in a `multipart/mixed` with the attachments when there are any.
fn with_body(builder: MessageBuilder, mail: &OutgoingMail) -> Result<lettre::Message, MessageError> {
    let built = match (&mail.html, mail.attachments.is_empty()) {
        (Some(html), true) => builder.multipart(MultiPart::alternative_plain_html(mail.text.clone(), html.clone())),
        (None, true) => builder.body(mail.text.clone()),
        (html, false) => {
            let mut mixed = match html {
                Some(html) => MultiPart::mixed().multipart(MultiPart::alternative_plain_html(mail.text.clone(), html.clone())),
                None => MultiPart::mixed().singlepart(SinglePart::plain(mail.text.clone())),
            };
            for attachment in &mail.attachments {
                // A type that passed `content_type_is_valid` and that `lettre` still refuses is an attachment fault; the
                // text of its error is not kept.
                let content_type = ContentType::parse(&attachment.content_type).map_err(|_| MessageError::Attachment)?;
                let part = LettreAttachment::new(attachment.filename.clone()).body(attachment.bytes.to_vec(), content_type);
                mixed = mixed.singlepart(part);
            }
            builder.multipart(mixed)
        }
    };
    // The text of a `lettre` error is not kept: it could hold a value.
    built.map_err(|_| MessageError::Build)
}

/// The message of `mail` from `sender`, with the Message-ID `<hex of id>@<id_domain>` (ruling 23). The envelope is
/// explicit (from the address of the sender to each to, cc and bcc address), so a bcc address is never in a header.
///
/// # Errors
/// `NoRecipient`, `Subject`, `TooLarge`, `Address`, `Name`, `Attachment` or `Origin` when a value is not valid; `Build`
/// when `lettre` refuses the envelope or the message.
pub fn build(sender: &Sender, mail: &OutgoingMail, id: [u8; 16]) -> Result<lettre::Message, MessageError> {
    let origin = check(mail)?;
    let forward: Vec<Address> = mail.to.iter().chain(&mail.cc).chain(&mail.bcc).map(|recipient| recipient.address.clone()).collect();
    let envelope = Envelope::new(Some(sender.from.email.clone()), forward).map_err(|_| MessageError::Build)?;
    let from_name = mail.from_name.clone().or_else(|| sender.from.name.clone());
    let mut builder = lettre::Message::builder()
        .from(Mailbox::new(from_name, sender.from.email.clone()))
        .subject(mail.subject.clone())
        .message_id(Some(format!("<{}@{}>", hex(&id), sender.id_domain)))
        .date_now();
    for recipient in &mail.to {
        builder = builder.to(recipient.mailbox());
    }
    for recipient in &mail.cc {
        builder = builder.cc(recipient.mailbox());
    }
    // Never `.bcc()`: the bcc addresses are in the envelope only.
    builder = builder.envelope(envelope);
    let default_reply_to = || sender.reply_to.clone().map(|address| Mailbox::new(None, address));
    if let Some(mailbox) = mail.reply_to.as_ref().map(Recipient::mailbox).or_else(default_reply_to) {
        builder = builder.reply_to(mailbox);
    }
    if let Some(value) = origin {
        builder = builder
            .raw_header(HeaderValue::new(AUTO_SUBMITTED, AUTO_SUBMITTED_VALUE.to_owned()))
            .raw_header(HeaderValue::new(ORIGIN, value));
    }
    with_body(builder, mail)
}
