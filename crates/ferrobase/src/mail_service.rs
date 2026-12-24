//! The mail of one backend (plan 1e-3, ruling 10): one owner of the capture mailer or the SMTP sender, which gives the
//! `Mailer` of auth. No line of this module holds an address, a subject, a text or a password; a send that fails gives
//! the fixed text of `SendError` or `MessageError`.
//!
//! The mail queue of auth does not retry a mail. That is on purpose for a send that gave `Unconfirmed`: the server may
//! have taken the mail late, and a second send would deliver it twice.
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

use anyhow::{Context as _, anyhow};
use ferrobase_auth::{
    Auth,
    mail::{CaptureMailer, CapturedAddress, CapturedAttachment, CapturedRecipients, Mail, MailError, MailKind, Mailer},
};
use ferrobase_data::Clock;
use ferrobase_js::mail::{
    AppMail, AppMailAttachment, AppMailContent, AppMailFuture, AppMailLimits, AppMailRefusal, AppMailRequest, AppMailSent,
    MailAutoSubmitted, MailHeader, MailOrigin as AppMailOrigin, MailRecipient,
};
use ferrobase_mail::Message;
use ferrobase_mail::message::{
    AUTO_SUBMITTED_HEADER, AppHeader, Attachment, AutoSubmitted, MailOrigin, MessageError, ORIGIN_HEADER, OutgoingMail, Recipient, Sender,
    build, parse_address, random_id, subject_is_valid,
};
use ferrobase_mail::smtp::{Credentials, Lane, SendError, SmtpSender};
use ferrobase_mail::templates::{Rendered, TemplateError, Templates};
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

use crate::mail_settings::{MailSettings, MailTransport};
use crate::rate_window::RateWindow;

/// The key of the secret that holds the SMTP password.
pub const PASSWORD_KEY: &str = "mail.smtp.password";

/// The password of mail from the secrets of the auth service (ruling 12). It is bound to the service after the open,
/// because the service needs the mailer first.
pub struct AuthCredentials {
    key: &'static str,
    auth: OnceLock<Weak<Auth>>,
}

impl AuthCredentials {
    /// Credentials that read the secret `key`; the server gives [`PASSWORD_KEY`].
    #[must_use]
    pub fn new(key: &'static str) -> Arc<AuthCredentials> {
        Arc::new(AuthCredentials { key, auth: OnceLock::new() })
    }

    /// Binds the credentials to `auth`. The first call counts; the service is held weakly, so the credentials, which
    /// the sender holds, never keep it alive.
    pub fn bind(&self, auth: &Arc<Auth>) {
        let _ = self.auth.set(Arc::downgrade(auth));
    }
}

impl std::fmt::Debug for AuthCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthCredentials").field("key", &self.key).finish_non_exhaustive()
    }
}

impl Credentials for AuthCredentials {
    fn generation(&self) -> u64 {
        self.auth.get().and_then(Weak::upgrade).map_or(0, |auth| *auth.secrets().changes().borrow())
    }

    fn password(&self) -> Result<Option<Zeroizing<String>>, SendError> {
        let Some(auth) = self.auth.get().and_then(Weak::upgrade) else { return Ok(None) };
        // The text of the error is not kept: it is no part of a log line.
        match auth.secrets().get(&auth, self.key) {
            Ok(found) => Ok(found.map(|(password, _)| password)),
            Err(_) => Err(SendError::Credentials),
        }
    }
}

/// The From of the message that the capture transport builds when `mail.from` is not set (ruling C6). The domain
/// `.invalid` never resolves, and the message is never sent.
const CAPTURE_FROM: &str = "noreply@capture.invalid";

/// Where the mails of the service go.
#[derive(Clone)]
enum Transport {
    /// The capture file and the last mails in memory.
    Capture(Arc<CaptureParts>),
    /// An SMTP server.
    Smtp(Arc<SmtpParts>),
}

/// The capture mailer, and the From of the message that it builds for the checks of a mail of server code (ruling
/// C6): so capture refuses the same mails as SMTP.
struct CaptureParts {
    mailer: CaptureMailer,
    from: Sender,
}

/// The sender of the SMTP transport and the From of each mail.
struct SmtpParts {
    sender: SmtpSender,
    from: Sender,
}

/// The mail of one backend (ruling 10).
pub struct MailService {
    transport: Transport,
    templates: Arc<Templates>,
    settings: MailSettings,
    clock: Arc<dyn Clock>,
    /// The mails of server code in the window of `mail.sendsPerMinute` (one slot a call, ruling R5).
    rate: Mutex<RateWindow>,
}

impl std::fmt::Debug for MailService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = match &self.transport {
            Transport::Capture(_) => "capture",
            Transport::Smtp(_) => "smtp",
        };
        f.debug_struct("MailService").field("transport", &kind).finish_non_exhaustive()
    }
}

impl MailService {
    /// Opens the capture file or starts the sender. It is synchronous and runs in the start of a backend, under the lock
    /// of the data directory. `clock` is the clock of the database: the window of `mail.sendsPerMinute` runs on it.
    ///
    /// # Errors
    /// The capture file cannot be opened, the settings fail the checks of the sender, or the sender does not start. The
    /// message holds no address and no host.
    pub fn open(
        settings: &MailSettings,
        data: &Path,
        templates: Arc<Templates>,
        hello: &str,
        credentials: Arc<AuthCredentials>,
        clock: Arc<dyn Clock>,
    ) -> anyhow::Result<Arc<MailService>> {
        let transport = match settings.transport {
            MailTransport::Capture => {
                let mailer = CaptureMailer::new(data).map_err(|error| anyhow!(error.message))?;
                let from = Sender::new(settings.from.as_deref().unwrap_or(CAPTURE_FROM), settings.reply_to.as_deref())
                    .map_err(|error| anyhow!("mail.from or mail.replyTo: {error}"))?;
                Transport::Capture(Arc::new(CaptureParts { mailer, from }))
            }
            MailTransport::Smtp => {
                let config = settings.smtp_config(hello)?;
                let from = settings.from.as_deref().context("the setting mail.from is required when mail.transport is smtp")?;
                let from =
                    Sender::new(from, settings.reply_to.as_deref()).map_err(|error| anyhow!("mail.from or mail.replyTo: {error}"))?;
                let sender = SmtpSender::start(config, credentials).map_err(|message| anyhow!(message))?;
                Transport::Smtp(Arc::new(SmtpParts { sender, from }))
            }
        };
        Ok(Arc::new(MailService { transport, templates, settings: settings.clone(), clock, rate: Mutex::new(RateWindow::default()) }))
    }

    /// The `Mailer` of auth.
    #[must_use]
    pub fn mailer(self: &Arc<Self>) -> Arc<dyn Mailer> {
        self.clone()
    }

    /// The templates of the app and of auth.
    #[must_use]
    pub fn templates(&self) -> &Arc<Templates> {
        &self.templates
    }

    /// The settings of mail.
    #[must_use]
    pub fn settings(&self) -> &MailSettings {
        &self.settings
    }

    /// The clock of the database.
    #[must_use]
    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }

    /// The last `limit` lines of the capture file, the oldest first, for `/_test/mail` of the test server; none for SMTP.
    /// It blocks (it reads the file under the file lock of the writer): call it on a blocking thread.
    ///
    /// # Errors
    /// The file cannot be read, its last 64 MiB do not hold the lines, a line is over 16 MiB or is not JSON.
    pub fn captured(&self, limit: usize) -> std::io::Result<Vec<serde_json::Value>> {
        match &self.transport {
            Transport::Capture(capture) => capture.mailer.tail(limit, CAPTURED_MAX_BYTES, CAPTURED_MAX_LINE),
            Transport::Smtp(_) => Ok(Vec::new()),
        }
    }

    /// Stops the SMTP sender for a test: each later send ends `SendError::Closed` before it connects. No effect on the
    /// capture transport.
    #[cfg(feature = "test-support")]
    pub fn close_smtp_sender(&self) {
        if let Transport::Smtp(parts) = &self.transport {
            parts.sender.close();
        }
    }
}

/// The most bytes of the capture file that [`MailService::captured`] reads, from its end.
const CAPTURED_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// The longest line of the capture file that [`MailService::captured`] reads: a longer line is an error, not a cut mail.
const CAPTURED_MAX_LINE: u64 = 16 * 1024 * 1024;

/// The error of a send: the fixed text of `SendError` or `MessageError`.
fn failed(error: impl std::fmt::Display) -> MailError {
    MailError(error.to_string())
}

impl Mailer for MailService {
    fn transport(&self) -> &'static str {
        match &self.transport {
            Transport::Capture(_) => "capture",
            Transport::Smtp(_) => "smtp",
        }
    }

    /// Runs on a worker of the mail queue (a thread of its own), so a wait on the sender blocks no async worker.
    fn send(&self, mail: Mail) -> Result<(), MailError> {
        match &self.transport {
            Transport::Capture(capture) => capture.mailer.send(mail),
            Transport::Smtp(parts) => {
                let SmtpParts { sender, from } = &**parts;
                let to = parse_address(&mail.to).map_err(failed)?;
                let reply_to = mail.reply_to.as_deref().map(parse_address).transpose().map_err(failed)?;
                let outgoing = OutgoingMail::single(to, reply_to, mail.subject, mail.text, mail.html);
                let id = random_id().ok_or_else(|| MailError("the system has no random source".to_owned()))?;
                let message = build(from, &outgoing, id).map_err(failed)?;
                sender.send_blocking(Lane::Auth, message).map(|_| ()).map_err(failed)
            }
        }
    }
}

fn refusal(code: &'static str, message: impl Into<String>) -> AppMailRefusal {
    AppMailRefusal { code, message: message.into() }
}

/// A `mail_deferred` refusal that is not an SMTP error (ruling C29: the mail certainly did not go): one `warn` line with
/// the kind and a fixed reason `code`, and no value of the mail (the same line as a failed SMTP send).
fn deferred_mail(code: &'static str, message: impl Into<String>) -> AppMailRefusal {
    tracing::warn!(kind = "app", code, "a mail of server code was not sent");
    refusal("mail_deferred", message)
}

fn invalid(message: &str) -> AppMailRefusal {
    refusal("invalid_request", message)
}

fn over_limit(message: &str) -> AppMailRefusal {
    refusal("limit_exceeded", message)
}

/// The refusal for a message that the builder did not build: the fixed text of the error, no value.
fn unbuilt(error: MessageError) -> AppMailRefusal {
    match error {
        MessageError::Build => deferred_mail("build", error.to_string()),
        MessageError::Address => refusal("invalid_email", error.to_string()),
        MessageError::Name
        | MessageError::Subject
        | MessageError::TooLarge
        | MessageError::Attachment
        | MessageError::Origin
        | MessageError::NoRecipient
        | MessageError::Header => invalid(&error.to_string()),
    }
}

/// The refusal for a send that the SMTP sender failed; the server's own text is never in it. Where the send stood
/// decides the code (ruling R12): `mail_failed` only when the outcome is unknown (the dot was sent and no reply came, or
/// the sender stopped after `dot_sent`), `mail_refused` for a refusal, and `mail_deferred` (certainly not sent) for the
/// rest.
fn undelivered(error: SendError, dot_sent: bool) -> AppMailRefusal {
    let code = match error {
        SendError::Refused { .. } => "mail_refused",
        SendError::Unconfirmed => "mail_failed",
        SendError::Closed if dot_sent => "mail_failed",
        SendError::Deferred { .. }
        | SendError::Tls
        | SendError::Network
        | SendError::Timeout
        | SendError::Credentials
        | SendError::Closed => "mail_deferred",
    };
    refusal(code, error.to_string())
}

/// What a mail of server code holds once the template is rendered.
struct Content {
    subject: String,
    text: String,
    html: Option<String>,
}

/// The content of `content`: a given subject is checked, a template is rendered on a blocking thread. A template of
/// auth is refused before the render: the values of its mail (a link, a code) are fixed, and server code must not make
/// a mail that looks like one.
async fn content_of(templates: &Arc<Templates>, content: AppMailContent) -> Result<Content, AppMailRefusal> {
    match content {
        AppMailContent::Given { subject, text, html } => {
            if !subject_is_valid(&subject) {
                return Err(invalid("the subject is not one line of 1 to 512 bytes"));
            }
            Ok(Content { subject, text, html })
        }
        AppMailContent::Template { name, data } => {
            if templates.is_fixed(&name) {
                return Err(invalid("a template of auth cannot be sent by server code"));
            }
            if !templates.has(&name) {
                return Err(refusal("not_found", TemplateError::NotFound(name).to_string()));
            }
            let templates = templates.clone();
            let rendered = ferrobase_log::spawn_blocking(move || templates.render(&name, &data))
                .await
                .map_err(|_| deferred_mail("render", "the mail template did not render"))?;
            match rendered {
                Ok(Rendered { subject, text, html }) => Ok(Content { subject, text, html }),
                Err(TemplateError::NotFound(name)) => Err(refusal("not_found", TemplateError::NotFound(name).to_string())),
                // The text names the template and the fault, and holds no value of the data (ruling 6).
                Err(error) => Err(invalid(&error.to_string())),
            }
        }
    }
}

/// The recipients of `list` (the field `field`: `to`, `cc`, `bcc` or `replyTo`), each address checked with
/// `parse_address`. A bad address is `invalid_email`; the message names the field, never the value.
fn recipients_of(field: &str, list: Vec<MailRecipient>) -> Result<Vec<Recipient>, AppMailRefusal> {
    list.into_iter()
        .map(|recipient| match parse_address(&recipient.address) {
            Ok(address) => Ok(Recipient { address, name: recipient.name }),
            Err(_) => Err(refusal("invalid_email", format!("an address of {field} is not one bare address"))),
        })
        .collect()
}

/// The `Auto-Submitted` value of the builder for the value of the request.
fn auto_submitted_of(value: MailAutoSubmitted) -> AutoSubmitted {
    match value {
        MailAutoSubmitted::AutoGenerated => AutoSubmitted::AutoGenerated,
        MailAutoSubmitted::AutoReplied => AutoSubmitted::AutoReplied,
        MailAutoSubmitted::AutoForwarded => AutoSubmitted::AutoForwarded,
        MailAutoSubmitted::No => AutoSubmitted::No,
    }
}

/// The origin of the builder: `package/<name>` of a parsed package name, or `app`.
fn origin_of(origin: &AppMailOrigin) -> MailOrigin {
    match origin {
        AppMailOrigin::App => MailOrigin::App,
        AppMailOrigin::Package(name) => MailOrigin::Package(name.as_str().to_owned()),
    }
}

/// The capture line of a mail of server code (ruling C7): `to` is the first `to` address, `recipients` holds each one,
/// the headers are `Auto-Submitted` with its value, the origin and the app header, and each attachment is its name, type,
/// length and SHA-256, never its bytes.
/// It runs on a blocking thread: the hash of 25 MiB would block an async worker.
fn captured(mail: OutgoingMail, origin: String) -> Mail {
    let address = |recipient: &Recipient| CapturedAddress { address: recipient.address.to_string(), name: recipient.name.clone() };
    let first = mail.to.first().map_or_default(|recipient| recipient.address.to_string());
    let attachments = mail
        .attachments
        .iter()
        .map(|attachment| CapturedAttachment {
            name: attachment.filename.clone(),
            content_type: attachment.content_type.clone(),
            bytes: u64::try_from(attachment.bytes.len()).unwrap_or(u64::MAX),
            sha256: Sha256::digest(&attachment.bytes).iter().map(|byte| format!("{byte:02x}")).collect(),
        })
        .collect();
    let recipients = CapturedRecipients {
        to: mail.to.iter().map(address).collect(),
        cc: mail.cc.iter().map(address).collect(),
        bcc: mail.bcc.iter().map(address).collect(),
    };
    // `Mail::auth` sets the base fields and leaves the fields of server code empty; the lines below fill them.
    let mut line = Mail::auth(first, MailKind::App, mail.subject, mail.text, mail.html, None);
    line.reply_to = mail.reply_to.as_ref().map(|recipient| recipient.address.to_string());
    line.reply_to_name = mail.reply_to.and_then(|recipient| recipient.name);
    line.recipients = Some(recipients);
    line.from_name = mail.from_name;
    let auto_submitted = (AUTO_SUBMITTED_HEADER.to_owned(), mail.auto_submitted.value().to_owned());
    line.headers = BTreeMap::from([auto_submitted, (ORIGIN_HEADER.to_owned(), origin)]);
    if let Some(AppHeader { name, value }) = mail.header {
        line.headers.insert(name, value);
    }
    line.attachments = attachments;
    line
}

/// Builds the message of `outgoing` from `sender` and checks its encoded size against `max_bytes`
/// (`mail.maxMessageBytes`). It runs on a blocking thread: lettre copies each attachment and writes its base64.
fn built(sender: &Sender, outgoing: &OutgoingMail, max_bytes: u64) -> Result<Message, AppMailRefusal> {
    let id = random_id().ok_or_else(|| deferred_mail("random", "the system has no random source"))?;
    let message = build(sender, outgoing, id).map_err(unbuilt)?;
    // `formatted` is a copy of the whole message: it is dropped here, before the send.
    let size = u64::try_from(message.formatted().len()).unwrap_or(u64::MAX);
    if size > max_bytes {
        return Err(over_limit("the encoded message is larger than mail.maxMessageBytes allows"));
    }
    Ok(message)
}

/// Hands the built mail to the transport: SMTP sends `message`; capture drops it and writes the line of `outgoing`.
async fn dispatch(
    transport: Transport,
    (outgoing, message): (OutgoingMail, Message),
    origin: String,
    recipients: u32,
) -> Result<AppMailSent, AppMailRefusal> {
    match transport {
        Transport::Capture(capture) => {
            drop(message);
            // The hash of the attachments and the write of the capture file block, so they run on a blocking thread.
            let written = ferrobase_log::spawn_blocking(move || capture.mailer.send(captured(outgoing, origin))).await;
            match written {
                // The capture transport refuses no recipient (ruling R8).
                Ok(Ok(())) => Ok(AppMailSent { transport: "capture", code: None, recipients, refused: Vec::new() }),
                Ok(Err(_)) | Err(_) => Err(deferred_mail("capture", "the mail could not be captured")),
            }
        }
        Transport::Smtp(parts) => {
            // The address texts of the request in the order of the envelope that `build` makes: to, then cc, then bcc.
            let addresses: Vec<String> =
                outgoing.to.iter().chain(&outgoing.cc).chain(&outgoing.bcc).map(|recipient| recipient.address.to_string()).collect();
            drop(outgoing);
            // One flag for this send; the clone here tells where a send that ended `Closed` stood (ruling C28).
            let dot = Arc::new(AtomicBool::new(false));
            match parts.sender.send_watched(Lane::App, message, dot.clone()).await {
                Ok(delivered) => {
                    let refused = refused_addresses(&addresses, &delivered.refused)?;
                    Ok(AppMailSent { transport: "smtp", code: Some(delivered.code), recipients, refused })
                }
                Err(error) => {
                    // The line holds the kind, the code and the SMTP code; never an address, a subject or the text of the server.
                    tracing::warn!(kind = "app", code = error.code(), smtp_code = ?error.smtp_code(), "a mail of server code was not sent");
                    Err(undelivered(error, dot.load(Ordering::SeqCst)))
                }
            }
        }
    }
}

/// The address texts of the request at the envelope indexes `refused` (ruling C22), in request order. An index with no
/// address is a bug, and no address is invented. It comes after the server took the mail for the other recipients, so
/// the outcome is not "certainly not sent": `mail_failed` (ruling R12), with one `warn` line.
fn refused_addresses(addresses: &[String], refused: &[usize]) -> Result<Vec<String>, AppMailRefusal> {
    refused.iter().map(|index| addresses.get(*index).cloned()).collect::<Option<Vec<String>>>().ok_or_else(|| {
        tracing::warn!(kind = "app", code = "refused", "a mail of server code was not sent");
        refusal("mail_failed", "the SMTP sender named a refused recipient that the mail does not have")
    })
}

/// One mail of server code, after the limits and the rate. The order: the addresses, the content, the build and the
/// size (on each transport, so capture refuses what SMTP refuses), the transport.
async fn deliver(
    transport: Transport,
    templates: Arc<Templates>,
    max_message_bytes: u64,
    request: AppMailRequest,
    recipients: u32,
) -> Result<AppMailSent, AppMailRefusal> {
    let AppMailRequest { origin, to, cc, bcc, reply_to, from_name, content, attachments, auto_submitted, header } = request;
    let to = recipients_of("to", to)?;
    let cc = recipients_of("cc", cc)?;
    let bcc = recipients_of("bcc", bcc)?;
    let reply_to = recipients_of("replyTo", reply_to.into_iter().collect())?.pop();
    let origin = origin_of(&origin);
    let origin_value = origin.header_value().map_err(unbuilt)?;
    let Content { subject, text, html } = content_of(&templates, content).await?;
    let attachments = attachments
        .into_iter()
        .map(|AppMailAttachment { name, content_type, bytes }| Attachment { filename: name, content_type, bytes })
        .collect();
    let outgoing = OutgoingMail {
        to,
        cc,
        bcc,
        reply_to,
        from_name,
        subject,
        text,
        html,
        attachments,
        origin: Some(origin),
        auto_submitted: auto_submitted_of(auto_submitted),
        header: header.map(|MailHeader { name, value }| AppHeader { name, value }),
    };
    let sender = match &transport {
        Transport::Capture(capture) => capture.from.clone(),
        Transport::Smtp(parts) => parts.from.clone(),
    };
    let checked = ferrobase_log::spawn_blocking(move || built(&sender, &outgoing, max_message_bytes).map(|message| (outgoing, message)))
        .await
        .map_err(|_| deferred_mail("build", "the message cannot be built"))??;
    let sent = dispatch(transport, checked, origin_value, recipients).await?;
    tracing::debug!(kind = "app", transport = sent.transport, "a mail of server code was sent");
    Ok(sent)
}

/// True when one address is in `to`, `cc` and `bcc` more than once, in ASCII lower case (ruling C3).
fn has_a_twice(request: &AppMailRequest) -> bool {
    let mut seen = HashSet::new();
    let mut all = request.to.iter().chain(&request.cc).chain(&request.bcc);
    all.any(|recipient| !seen.insert(recipient.address.to_ascii_lowercase()))
}

impl MailService {
    /// The checks of a mail that need no build, in order: a `to`, no address twice (ruling C15: a direct `send` cannot
    /// skip the checks of the read), and the limits of the settings, each with its code (ruling R4). Gives the number of
    /// recipients. A refusal takes no slot of the rate.
    fn admit(&self, request: &AppMailRequest) -> Result<u32, AppMailRefusal> {
        let settings = &self.settings;
        if request.to.is_empty() {
            return Err(invalid("a mail needs at least one to address"));
        }
        if has_a_twice(request) {
            return Err(invalid("an address is in to, cc and bcc more than once"));
        }
        let too_many = || refusal("too_many_recipients", "a mail has more recipients (to, cc and bcc) than mail.maxRecipients allows");
        let count = u64::try_from(request.recipients()).unwrap_or(u64::MAX);
        if count > u64::from(settings.max_recipients) {
            return Err(too_many());
        }
        if u64::try_from(request.attachments.len()).unwrap_or(u64::MAX) > u64::from(settings.max_attachments) {
            return Err(over_limit("a mail has more attachments than mail.maxAttachments allows"));
        }
        if request.attachment_bytes() > settings.max_attachment_bytes {
            return Err(refusal("attachment_too_large", "the attachments of a mail have more bytes than mail.maxAttachmentBytes allows"));
        }
        // Under `mail.maxRecipients`, a `u32`: the conversion cannot fail.
        u32::try_from(count).map_err(|_| too_many())
    }

    /// Counts one mail of server code in the window (ruling R5: one slot a call, whatever its recipient count); the
    /// refusal when the window is full.
    fn take_slot(&self) -> Result<(), AppMailRefusal> {
        let limit = self.settings.sends_per_minute;
        let taken = self.rate.lock().unwrap_or_else(PoisonError::into_inner).take(self.clock.now_ms(), 1, limit);
        if taken {
            return Ok(());
        }
        Err(refusal("rate_limited", format!("server code sends at most {limit} mails a minute (mail.sendsPerMinute)")))
    }
}

/// The mail of server code (ruling 18 to 20): bare addresses in to, cc and bcc, a template that is not a template of auth
/// or a given subject and text, the From of `mail.from` (with an optional name of the call), the limits of the
/// settings, and one slot of `mail.sendsPerMinute` for each call (ruling R5).
impl AppMail for MailService {
    fn send(&self, request: AppMailRequest) -> AppMailFuture {
        // The limits and the rate are checked before the build and the wait for a connection permit; a send that fails
        // later still counts.
        let admitted = self.admit(&request).and_then(|recipients| self.take_slot().map(|()| recipients));
        let recipients = match admitted {
            Ok(recipients) => recipients,
            Err(refused) => return Box::pin(std::future::ready(Err(refused))),
        };
        let max_message_bytes = self.settings.max_message_bytes;
        Box::pin(deliver(self.transport.clone(), self.templates.clone(), max_message_bytes, request, recipients))
    }

    fn limits(&self) -> AppMailLimits {
        let settings = &self.settings;
        AppMailLimits {
            max_recipients: settings.max_recipients,
            max_attachments: settings.max_attachments,
            max_attachment_bytes: settings.max_attachment_bytes,
            max_message_bytes: settings.max_message_bytes,
            sends_per_minute: settings.sends_per_minute,
        }
    }
}

/// The warnings of each start of `serve` (not `dev`), written once. `public_host` is the host of the public URL.
///
/// - Ruling 21: the transport is `capture` and the public host is not a loopback host.
/// - Ruling 13: a user name and no password (the read is synchronous: the start is, and it holds the data lock).
pub fn warn_at_start(settings: &MailSettings, public_host: &str, auth: &Auth) {
    if settings.transport == MailTransport::Capture && !ferrobase_mail::smtp::is_loopback_host(public_host) {
        tracing::warn!("mail.transport is capture: this public server sends no mail");
    }
    if settings.transport == MailTransport::Smtp && settings.username.is_some() {
        match auth.secrets().get(auth, PASSWORD_KEY) {
            Ok(Some(_)) => {}
            Ok(None) => tracing::warn!(
                "mail.smtp.username is set and the secret mail.smtp.password is not: each mail fails until the secret is set"
            ),
            Err(_) => tracing::warn!("the secret mail.smtp.password cannot be read: each mail fails until it can be"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{deferred_mail, refused_addresses, unbuilt};

    /// Each failure that is no SMTP error is `mail_deferred` (ruling C29) and one warn line with the kind and a reason,
    /// and no value.
    #[test]
    fn a_failure_that_is_no_smtp_error_is_one_warn_line() {
        let log = ferrobase_testlog::Capturing::start();
        let capture = deferred_mail("capture", "the mail could not be captured");
        let build = unbuilt(ferrobase_mail::message::MessageError::Build);
        assert_eq!((capture.code, build.code), ("mail_deferred", "mail_deferred"));
        let events = log.all();
        assert_eq!(events.len(), 2, "{events:?}");
        for (event, code) in events.iter().zip(["capture", "build"]) {
            assert_eq!(event.level, tracing::Level::WARN);
            assert_eq!((event.field("kind"), event.field("code")), (Some("app"), Some(code)), "{:?}", event.fields);
        }
    }

    /// A refused index with no address is a bug after the server took the mail for the other recipients: the outcome
    /// is not "certainly not sent", so it is `mail_failed`, with one warn line and no address.
    #[test]
    fn a_refused_index_with_no_address_is_mail_failed() {
        let log = ferrobase_testlog::Capturing::start();
        let addresses = vec!["ann@b.example".to_owned()];
        assert_eq!(refused_addresses(&addresses, &[0]), Ok(addresses.clone()));
        let refusal = refused_addresses(&addresses, &[0, 1]).expect_err("index 1 has no address");
        assert_eq!(refusal.code, "mail_failed");
        assert!(!refusal.message.contains('@'), "{}", refusal.message);
        let events = log.all();
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!((events[0].level, events[0].field("code")), (tracing::Level::WARN, Some("refused")));
        assert!(!format!("{:?}", events[0].fields).contains('@'), "{:?}", events[0].fields);
    }
}
