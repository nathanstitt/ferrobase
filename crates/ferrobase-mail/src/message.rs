//! The message builder: one mail to one address, with our own check of each header value.

use std::str::FromStr;

use lettre::Address;
use lettre::message::{Mailbox, MultiPart};

/// The longest address (RFC 5321).
pub const MAX_ADDRESS_BYTES: usize = 254;
const MAX_NAME_BYTES: usize = 128;
const MAX_SUBJECT_BYTES: usize = 512;
const MAX_PART_BYTES: usize = 1024 * 1024;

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
/// character or a bidi control (the last two hide or reorder text). The subject check of the templates shares it.
pub(crate) fn hidden_in_header(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{2028}' | '\u{2029}' | '\u{200b}'..='\u{200d}' | '\u{feff}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        )
}

fn name_is_valid(name: &str) -> bool {
    (1..=MAX_NAME_BYTES).contains(&name.len()) && !name.chars().any(|c| hidden_in_header(c) || matches!(c, '"' | '<' | '>'))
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
}

/// One mail to one address.
#[derive(Clone)]
pub struct OutgoingMail {
    /// The one recipient.
    pub to: Address,
    /// A Reply-To that replaces the default of the sender.
    pub reply_to: Option<Address>,
    /// The subject: one line.
    pub subject: String,
    /// The plain text part.
    pub text: String,
    /// The optional HTML part.
    pub html: Option<String>,
}

impl std::fmt::Debug for OutgoingMail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutgoingMail").field("html", &self.html.is_some()).finish_non_exhaustive()
    }
}

/// The message of `mail` from `sender`, with the Message-ID `<hex of id>@<id_domain>` (ruling 23).
///
/// # Errors
/// `Subject` or `TooLarge` when a value is over its limit; `Build` when `lettre` refuses the message.
pub fn build(sender: &Sender, mail: &OutgoingMail, id: [u8; 16]) -> Result<lettre::Message, MessageError> {
    if !subject_is_valid(&mail.subject) {
        return Err(MessageError::Subject);
    }
    let html_len = mail.html.as_ref().map_or(0, String::len);
    if mail.text.len() > MAX_PART_BYTES || html_len > MAX_PART_BYTES {
        return Err(MessageError::TooLarge);
    }
    // The fields of `OutgoingMail` are public: a caller can set an address that skipped `parse_address`.
    recheck(&mail.to)?;
    mail.reply_to.as_ref().map_or(Ok(()), recheck)?;
    let reply_to = mail.reply_to.clone().or_else(|| sender.reply_to.clone());
    let mut builder = lettre::Message::builder()
        .from(sender.from.clone())
        .to(Mailbox::new(None, mail.to.clone()))
        .subject(mail.subject.clone())
        .message_id(Some(format!("<{}@{}>", hex(&id), sender.id_domain)))
        .date_now();
    if let Some(address) = reply_to {
        builder = builder.reply_to(Mailbox::new(None, address));
    }
    let built = match &mail.html {
        Some(html) => builder.multipart(MultiPart::alternative_plain_html(mail.text.clone(), html.clone())),
        None => builder.body(mail.text.clone()),
    };
    // The text of a `lettre` error is not kept: it could hold a value.
    built.map_err(|_| MessageError::Build)
}
