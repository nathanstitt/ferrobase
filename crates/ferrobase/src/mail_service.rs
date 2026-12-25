//! The mail of one backend (plan 1e-3, ruling 10): one owner of the capture mailer or the SMTP sender, which gives the
//! `Mailer` of auth. No line of this module holds an address, a subject, a text or a password; a send that fails gives
//! the fixed text of `SendError` or `MessageError`.
//!
//! The mail queue of auth does not retry a mail. That is on purpose for a send that gave `Unconfirmed`: the server may
//! have taken the mail late, and a second send would deliver it twice.
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

use anyhow::{Context as _, anyhow};
use ferrobase_auth::{
    Auth,
    mail::{CaptureMailer, CapturedAddress, CapturedAttachment, CapturedRecipients, DroppedMail, Mail, MailError, MailKind, Mailer},
};
use ferrobase_data::{Clock, PackageName};
use ferrobase_js::mail::{
    AppMail, AppMailAttachment, AppMailContent, AppMailFuture, AppMailLimits, AppMailRefusal, AppMailRequest, AppMailSent,
    MailAutoSubmitted, MailHeader, MailOrigin as AppMailOrigin, MailRecipient,
};
use ferrobase_mail::message::{
    AUTO_SUBMITTED_HEADER, AppHeader, Attachment, AutoSubmitted, MailOrigin, MessageError, ORIGIN_HEADER, OutgoingMail, Recipient, Sender,
    build, parse_address, random_id, subject_is_valid,
};
use ferrobase_mail::smtp::{Credentials, Formatted, Lane, SendError, SmtpSender};
use ferrobase_mail::templates::{Rendered, TemplateError, Templates};
use sha2::{Digest as _, Sha256};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, TryAcquireError, watch};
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
    /// The capture file, and the last mails in memory for a start of `ferrobase test-server`.
    Capture(Arc<Captured>),
    /// An SMTP server.
    Smtp(Arc<SmtpParts>),
}

/// The capture mailer, the From of the message that it builds for the checks of a mail of server code (ruling C6: so
/// capture refuses the same mails as SMTP), and the last `keep` mails in memory when the start gave a `keep` (plan
/// test-e2e, ruling 10).
///
/// Only a start of `ferrobase test-server` gives a `keep`: the mails hold live links and tokens, so `serve` and `dev`
/// keep none (owner answer 1). Only `/_test/mail` reads them. A new service per open, so a reset empties them.
struct Captured {
    mailer: CaptureMailer,
    from: Sender,
    kept: Option<Kept>,
}

/// The last mails of a [`Captured`], the oldest first, at most `keep`, and the last mails that auth dropped (plan test-e2e,
/// Task 5c), also at most `keep`, with the count of all of them.
struct Kept {
    keep: usize,
    mails: Mutex<VecDeque<Mail>>,
    dropped: Mutex<Dropped>,
}

/// The mails that auth did not send and that no error reports ([`Mailer::dropped`]).
#[derive(Default)]
struct Dropped {
    /// The last ones, the oldest first.
    last: VecDeque<DroppedMail>,
    /// Each one since the open, also those that left `last`.
    count: u64,
}

impl Captured {
    fn new(mailer: CaptureMailer, from: Sender, keep: Option<usize>) -> Captured {
        let kept = keep.map(|keep| Kept { keep, mails: Mutex::new(VecDeque::new()), dropped: Mutex::default() });
        Captured { mailer, from, kept }
    }

    /// Keeps `mail` with the dropped mails when the service keeps mails; the oldest goes when the memory holds `keep`.
    fn dropped(&self, mail: DroppedMail) {
        let Some(kept) = &self.kept else { return };
        let mut dropped = kept.dropped.lock().unwrap_or_else(PoisonError::into_inner);
        dropped.count = dropped.count.saturating_add(1);
        while dropped.last.len() >= kept.keep && dropped.last.pop_front().is_some() {}
        if kept.keep > 0 {
            dropped.last.push_back(mail);
        }
    }

    /// The kept dropped mails, the oldest first; `None` when the service keeps no mails.
    fn kept_dropped(&self) -> Option<Vec<DroppedMail>> {
        self.kept.as_ref().map(|kept| kept.dropped.lock().unwrap_or_else(PoisonError::into_inner).last.iter().cloned().collect())
    }

    /// The count of the dropped mails since the open; `None` when the service keeps no mails.
    fn dropped_count(&self) -> Option<u64> {
        self.kept.as_ref().map(|kept| kept.dropped.lock().unwrap_or_else(PoisonError::into_inner).count)
    }

    /// Writes the mail to the capture file and, when the service keeps mails, keeps a copy; the oldest copy goes when
    /// the memory holds `keep`. A mail that the file did not take is not kept.
    fn send(&self, mail: Mail) -> Result<(), MailError> {
        let Some(kept) = &self.kept else { return self.mailer.send(mail) };
        let copy = mail.clone();
        self.mailer.send(mail)?;
        let mut mails = kept.mails.lock().unwrap_or_else(PoisonError::into_inner);
        while mails.len() >= kept.keep && mails.pop_front().is_some() {}
        if kept.keep > 0 {
            mails.push_back(copy);
        }
        Ok(())
    }

    /// The kept mails, the oldest first; `None` when the service keeps none.
    fn kept(&self) -> Option<Vec<Mail>> {
        self.kept.as_ref().map(|kept| kept.mails.lock().unwrap_or_else(PoisonError::into_inner).iter().cloned().collect())
    }
}

/// The sender of the SMTP transport and the From of each mail.
struct SmtpParts {
    sender: SmtpSender,
    from: Sender,
}

/// The windows of the rate of server code: one of `mail.sendsPerMinute` for the whole server, and one of
/// `mail.packageSendsPerMinute` for each package that sent (final fix M2). The map holds one entry for each package
/// name that sent a mail; the names come from the natives of a call (ruling C14), so they are the installed packages.
#[derive(Default)]
struct RateWindows {
    total: RateWindow,
    packages: HashMap<PackageName, RateWindow>,
}

/// The window that refused a send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FullWindow {
    /// The window of the package.
    Package,
    /// The window of the whole server.
    Total,
}

impl RateWindows {
    /// Takes one slot of the window of `package` and one of the total at `now`, all or none: a refusal of either
    /// window takes no slot of the other.
    fn take(&mut self, now: i64, package: &PackageName, total_limit: u32, package_limit: u32) -> Result<(), FullWindow> {
        let window = self.packages.entry(package.clone()).or_default();
        if !window.fits(now, 1, package_limit) {
            return Err(FullWindow::Package);
        }
        if !self.total.fits(now, 1, total_limit) {
            return Err(FullWindow::Total);
        }
        // Both fit, under the one lock, at the same `now`: the two takes cannot fail.
        window.take(now, 1, package_limit);
        self.total.take(now, 1, total_limit);
        Ok(())
    }
}

/// The byte budget of the mails of server code in flight (final fix S2): (`mail.smtp.pool` + 1) ×
/// `mail.maxMessageBytes`, in permits of 1 KiB. A send takes the estimated encoded size of its message before the build
/// and holds it until the send ends, on both transports, so the copies of a message that the service makes (the copy of
/// each attachment, the base64 body, the formatted text) stay bounded however many sends wait for a connection.
struct ByteBudget {
    permits: Arc<Semaphore>,
    capacity_kib: u32,
    /// The count of the sends that wait for the budget now.
    waiting: watch::Sender<usize>,
}

/// The count of the sends that wait for the budget; the drop of the guard takes the send out of it.
struct BudgetWait<'a>(&'a watch::Sender<usize>);

impl<'a> BudgetWait<'a> {
    fn enter(count: &'a watch::Sender<usize>) -> BudgetWait<'a> {
        count.send_modify(|waiting| *waiting += 1);
        BudgetWait(count)
    }
}

impl Drop for BudgetWait<'_> {
    fn drop(&mut self) {
        self.0.send_modify(|waiting| *waiting = waiting.saturating_sub(1));
    }
}

impl ByteBudget {
    fn new(settings: &MailSettings) -> ByteBudget {
        let pool = u64::try_from(settings.pool).unwrap_or(u64::MAX).saturating_add(1);
        let kib = pool.saturating_mul(settings.max_message_bytes).div_ceil(1024);
        // At most 65 × 35 MiB, so about 2.3 million permits: far below `u32::MAX` and `Semaphore::MAX_PERMITS`.
        let capacity_kib = u32::try_from(kib).unwrap_or(u32::MAX).max(1);
        ByteBudget {
            permits: Arc::new(Semaphore::new(usize::try_from(capacity_kib).unwrap_or(usize::MAX))),
            capacity_kib,
            waiting: watch::channel(0).0,
        }
    }

    /// The permits of `bytes` (at least 1 KiB, at most the whole budget, so one send always fits), when they are free.
    async fn take(&self, bytes: u64) -> Result<OwnedSemaphorePermit, AppMailRefusal> {
        let kib = u32::try_from(bytes.div_ceil(1024)).unwrap_or(u32::MAX).clamp(1, self.capacity_kib);
        let stopped = || deferred_mail("budget", "the mail service is stopped");
        match self.permits.clone().try_acquire_many_owned(kib) {
            Ok(permit) => return Ok(permit),
            Err(TryAcquireError::Closed) => return Err(stopped()),
            Err(TryAcquireError::NoPermits) => {}
        }
        let _waiting = BudgetWait::enter(&self.waiting);
        self.permits.clone().acquire_many_owned(kib).await.map_err(|_| stopped())
    }
}

/// The mail of one backend (ruling 10).
pub struct MailService {
    transport: Transport,
    templates: Arc<Templates>,
    settings: MailSettings,
    clock: Arc<dyn Clock>,
    /// The windows of `mail.sendsPerMinute` and `mail.packageSendsPerMinute` (one slot a call, ruling R5), under one lock.
    rate: Mutex<RateWindows>,
    /// The bytes of the mails of server code in flight (final fix S2).
    budget: Arc<ByteBudget>,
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
    /// `keep` is the number of the last captured mails that the service keeps in memory for `/_test/mail`: only a start of
    /// `ferrobase test-server` gives one (`crate::test_server::mail_kept`); `None` keeps none.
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
        keep: Option<usize>,
    ) -> anyhow::Result<Arc<MailService>> {
        let transport = match settings.transport {
            MailTransport::Capture => {
                let mailer = CaptureMailer::new(data).map_err(|error| anyhow!(error.message))?;
                let from = Sender::new(settings.from.as_deref().unwrap_or(CAPTURE_FROM), settings.reply_to.as_deref())
                    .map_err(|error| anyhow!("mail.from or mail.replyTo: {error}"))?;
                Transport::Capture(Arc::new(Captured::new(mailer, from, keep)))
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
        Ok(Arc::new(MailService {
            transport,
            templates,
            settings: settings.clone(),
            clock,
            rate: Mutex::new(RateWindows::default()),
            budget: Arc::new(ByteBudget::new(settings)),
        }))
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

    /// The captured mails that the service keeps in memory, the oldest first; `None` when it keeps none (the open gave no
    /// `keep`, or the transport is `smtp`).
    #[must_use]
    pub fn kept(&self) -> Option<Vec<Mail>> {
        match &self.transport {
            Transport::Capture(captured) => captured.kept(),
            Transport::Smtp(_) => None,
        }
    }

    /// The mails that auth dropped (a throttle, an address of no user; plan test-e2e, Task 5c) that the service keeps,
    /// the oldest first; `None` when it keeps no mails (as [`MailService::kept`]).
    #[must_use]
    pub fn kept_dropped(&self) -> Option<Vec<DroppedMail>> {
        match &self.transport {
            Transport::Capture(captured) => captured.kept_dropped(),
            Transport::Smtp(_) => None,
        }
    }

    /// The count of the mails that auth dropped since the open, also those that left [`MailService::kept_dropped`];
    /// `None` when the service keeps no mails.
    #[must_use]
    pub fn dropped_count(&self) -> Option<u64> {
        match &self.transport {
            Transport::Capture(captured) => captured.dropped_count(),
            Transport::Smtp(_) => None,
        }
    }

    /// The free part of the byte budget of the mails in flight, in KiB, for a test.
    #[cfg(feature = "test-support")]
    pub fn budget_free_kib(&self) -> usize {
        self.budget.permits.available_permits()
    }

    /// The count of the sends that wait for the byte budget now; a test waits on it with `wait_for`.
    #[cfg(feature = "test-support")]
    pub fn budget_waiting(&self) -> watch::Receiver<usize> {
        self.budget.waiting.subscribe()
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

    /// Only a service that keeps mails (`ferrobase test-server`) keeps a record; `serve` and `dev` keep none.
    fn dropped(&self, mail: DroppedMail) {
        if let Transport::Capture(capture) = &self.transport {
            capture.dropped(mail);
        }
    }

    /// Runs on a worker of the mail queue (a thread of its own), so a wait on the sender blocks no async worker.
    fn send(&self, mail: Mail) -> Result<(), MailError> {
        match &self.transport {
            Transport::Capture(capture) => capture.send(mail),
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

/// The bytes of `length` bytes in base64, with a line break after each 76 characters.
fn base64_lines(length: u64) -> u64 {
    let text = length.div_ceil(3).saturating_mul(4);
    text.saturating_add(text.div_ceil(76).saturating_mul(2))
}

/// The bytes of a message that the budget holds for a part: its headers and its boundary.
const PART_OVERHEAD: u64 = 512;

/// The bytes of a message that the budget holds for the headers that hold no text of the app.
const MESSAGE_OVERHEAD: u64 = 4096;

/// An upper bound of the encoded size of the message of `outgoing` (final fix S2), for the byte budget: each text and
/// each attachment in base64 (the largest form that lettre writes), each header text two times (an encoded word), and a
/// fixed part for each part and for the message.
fn estimated_bytes(outgoing: &OutgoingMail) -> u64 {
    let len = |text: &str| u64::try_from(text.len()).unwrap_or(u64::MAX);
    let recipients = outgoing.to.iter().chain(&outgoing.cc).chain(&outgoing.bcc).chain(&outgoing.reply_to);
    let addresses = recipients.fold(0_u64, |sum, recipient| {
        let name = recipient.name.as_deref().map_or(0, len);
        sum.saturating_add(len(recipient.address.as_ref())).saturating_add(name.saturating_mul(2)).saturating_add(16)
    });
    let headers = len(&outgoing.subject)
        .saturating_add(outgoing.from_name.as_deref().map_or(0, len))
        .saturating_add(outgoing.header.as_ref().map_or(0, |header| len(&header.name).saturating_add(len(&header.value))))
        .saturating_mul(2);
    let texts = base64_lines(len(&outgoing.text)).saturating_add(outgoing.html.as_deref().map_or(0, |html| base64_lines(len(html))));
    let attachments = outgoing.attachments.iter().fold(0_u64, |sum, attachment| {
        let bytes = u64::try_from(attachment.bytes.len()).unwrap_or(u64::MAX);
        sum.saturating_add(base64_lines(bytes))
            .saturating_add(len(&attachment.filename).saturating_mul(3))
            .saturating_add(len(&attachment.content_type))
            .saturating_add(PART_OVERHEAD)
    });
    MESSAGE_OVERHEAD
        .saturating_add(addresses)
        .saturating_add(headers)
        .saturating_add(texts)
        .saturating_add(PART_OVERHEAD * 2)
        .saturating_add(attachments)
}

/// Builds the message of `outgoing` from `sender` and checks its encoded size against `max_bytes`
/// (`mail.maxMessageBytes`). It runs on a blocking thread: lettre copies each attachment and writes its base64. The
/// formatted bytes are made once, for the size check and for the send (final fix S2), and the `Message` is dropped. When
/// `keep_attachments` is false (SMTP), the attachment bytes of the request are dropped once the message has its copy;
/// the capture transport keeps them for the SHA-256 of its line.
fn built(
    sender: &Sender,
    mut outgoing: OutgoingMail,
    max_bytes: u64,
    keep_attachments: bool,
) -> Result<(OutgoingMail, Formatted), AppMailRefusal> {
    let id = random_id().ok_or_else(|| deferred_mail("random", "the system has no random source"))?;
    let message = build(sender, &outgoing, id).map_err(unbuilt)?;
    if !keep_attachments {
        outgoing.attachments = Vec::new();
    }
    let formatted = Formatted::new(&message);
    drop(message);
    let size = u64::try_from(formatted.len()).unwrap_or(u64::MAX);
    if size > max_bytes {
        return Err(over_limit("the encoded message is larger than mail.maxMessageBytes allows"));
    }
    Ok((outgoing, formatted))
}

/// Hands the built mail to the transport: SMTP sends `message`; capture drops it and writes the line of `outgoing`.
/// `budget` is the part of the byte budget of the send: it is held until the transport ends.
async fn dispatch(
    transport: Transport,
    (outgoing, message): (OutgoingMail, Formatted),
    budget: OwnedSemaphorePermit,
    origin: String,
    recipients: u32,
) -> Result<AppMailSent, AppMailRefusal> {
    match transport {
        Transport::Capture(capture) => {
            drop(message);
            // The hash of the attachments and the write of the capture file block, so they run on a blocking thread. The
            // closure holds the part of the budget: a dropped call does not end the blocking work, so the part comes back
            // only when the work ends.
            let written = ferrobase_log::spawn_blocking(move || {
                let _budget = budget;
                capture.send(captured(outgoing, origin))
            })
            .await;
            match written {
                // The capture transport refuses no recipient (ruling R8).
                Ok(Ok(())) => Ok(AppMailSent { transport: "capture", code: None, recipients, refused: Vec::new() }),
                Ok(Err(_)) | Err(_) => Err(deferred_mail("capture", "the mail could not be captured")),
            }
        }
        Transport::Smtp(parts) => {
            // A dropped call ends its send (`send_watched` aborts its task), so the future can hold the part of the budget.
            let _budget = budget;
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

/// One mail of server code, after the limits and the rate. The order: the addresses, the content, the byte budget, the
/// build and the size (on each transport, so capture refuses what SMTP refuses), the transport. The part of the budget
/// is held until the transport ends, and comes back on each path (the permit is dropped). The blocking build and the
/// blocking capture write hold it in their closures, so a dropped call gives it back only when that work ends.
async fn deliver(
    transport: Transport,
    templates: Arc<Templates>,
    budget: Arc<ByteBudget>,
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
    let (sender, keep_attachments) = match &transport {
        Transport::Capture(capture) => (capture.from.clone(), true),
        Transport::Smtp(parts) => (parts.from.clone(), false),
    };
    let part = budget.take(estimated_bytes(&outgoing)).await?;
    // The build closure holds the part: a dropped call does not end the blocking build, so the part comes back only when
    // the build ends (a refused build drops it there).
    let (checked, part) = ferrobase_log::spawn_blocking(move || {
        let checked = built(&sender, outgoing, max_message_bytes, keep_attachments);
        checked.map(|checked| (checked, part))
    })
    .await
    .map_err(|_| deferred_mail("build", "the message cannot be built"))??;
    let sent = dispatch(transport, checked, part, origin_value, recipients).await?;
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

    /// Counts one mail of server code of `origin` (ruling R5: one slot a call, whatever its recipient count) in the
    /// window of its package and in the total, all or none (final fix M2); the refusal names the key of the full window.
    fn take_slot(&self, origin: &AppMailOrigin) -> Result<(), AppMailRefusal> {
        let package = match origin {
            AppMailOrigin::App => PackageName::app(),
            AppMailOrigin::Package(name) => name.clone(),
        };
        let (total, per_package) = (self.settings.sends_per_minute, self.settings.package_limit());
        let taken = self.rate.lock().unwrap_or_else(PoisonError::into_inner).take(self.clock.now_ms(), &package, total, per_package);
        match taken {
            Ok(()) => Ok(()),
            Err(FullWindow::Package) => {
                Err(refusal("rate_limited", format!("a package sends at most {per_package} mails a minute (mail.packageSendsPerMinute)")))
            }
            Err(FullWindow::Total) => {
                Err(refusal("rate_limited", format!("server code sends at most {total} mails a minute (mail.sendsPerMinute)")))
            }
        }
    }
}

/// The mail of server code (ruling 18 to 20): bare addresses in to, cc and bcc, a template that is not a template of auth
/// or a given subject and text, the From of `mail.from` (with an optional name of the call), the limits of the
/// settings, and one slot of `mail.sendsPerMinute` for each call (ruling R5).
impl AppMail for MailService {
    fn send(&self, request: AppMailRequest) -> AppMailFuture {
        // The limits and the rate are checked before the build and the wait for a connection permit; a send that fails
        // later still counts.
        let admitted = self.admit(&request).and_then(|recipients| self.take_slot(&request.origin).map(|()| recipients));
        let recipients = match admitted {
            Ok(recipients) => recipients,
            Err(refused) => return Box::pin(std::future::ready(Err(refused))),
        };
        let max_message_bytes = self.settings.max_message_bytes;
        Box::pin(deliver(self.transport.clone(), self.templates.clone(), self.budget.clone(), max_message_bytes, request, recipients))
    }

    fn limits(&self) -> AppMailLimits {
        let settings = &self.settings;
        AppMailLimits {
            max_recipients: settings.max_recipients,
            max_attachments: settings.max_attachments,
            max_attachment_bytes: settings.max_attachment_bytes,
            max_message_bytes: settings.max_message_bytes,
            sends_per_minute: settings.sends_per_minute,
            package_sends_per_minute: settings.package_limit(),
        }
    }
}

/// The warning of a start when a layer sets `mail.packageSendsPerMinute` at or above `mail.sendsPerMinute` (final fix
/// M2): then one package can use the whole rate of the server. The derived default (half of the total) gives none.
pub fn warn_package_rate(settings: &MailSettings) {
    if settings.package_sends_per_minute.is_some_and(|set| set >= settings.sends_per_minute) {
        tracing::warn!("mail.packageSendsPerMinute is at or above mail.sendsPerMinute: one package can send all the mail of server code");
    }
}

/// The warnings of each start of `serve` (not `dev`), written once. `public_host` is the host of the public URL.
///
/// - Ruling 21: the transport is `capture` and the public host is not a loopback host.
/// - Ruling 13: a user name and no password (the read is synchronous: the start is, and it holds the data lock).
pub fn warn_at_start(settings: &MailSettings, public_host: &str, auth: &Auth) {
    warn_package_rate(settings);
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
    use super::{CAPTURE_FROM, Captured, FullWindow, RateWindows, deferred_mail, refused_addresses, unbuilt};
    use ferrobase_auth::mail::{CaptureMailer, Mail, MailKind};
    use ferrobase_data::PackageName;
    use ferrobase_mail::message::Sender;

    fn mail(to: &str) -> Mail {
        Mail::auth(to.to_string(), MailKind::App, "s".to_string(), "t".to_string(), None, None)
    }

    /// The capture of the directory `dir`, with the From of a start with no `mail.from`.
    fn capture(dir: &std::path::Path, keep: Option<usize>) -> Captured {
        Captured::new(CaptureMailer::new(dir).unwrap(), Sender::new(CAPTURE_FROM, None).unwrap(), keep)
    }

    /// Ruling 10 of plan test-e2e: with a `keep`, the capture keeps the last `keep` mails in memory, the oldest first, and
    /// each mail is in the capture file too; with no `keep` it keeps none and still writes the file.
    #[test]
    fn the_capture_keeps_the_last_mails_only_with_a_keep() {
        let dir = ferrobase_testlog::private_tempdir();
        let kept = capture(dir.path(), Some(2));
        for to in ["a@x.test", "b@x.test", "c@x.test"] {
            kept.send(mail(to)).unwrap();
        }
        let tos: Vec<String> = kept.kept().unwrap().into_iter().map(|mail| mail.to).collect();
        assert_eq!(tos, ["b@x.test", "c@x.test"]);
        let file = std::fs::read_to_string(dir.path().join(ferrobase_auth::mail::CAPTURE_FILE)).unwrap();
        assert_eq!(file.lines().count(), 3, "{file}");

        let other = ferrobase_testlog::private_tempdir();
        let none = capture(other.path(), None);
        none.send(mail("a@x.test")).unwrap();
        assert!(none.kept().is_none());
        let file = std::fs::read_to_string(other.path().join(ferrobase_auth::mail::CAPTURE_FILE)).unwrap();
        assert_eq!(file.lines().count(), 1, "{file}");
    }

    /// Task 5c of plan test-e2e: with a `keep`, the capture keeps the last `keep` dropped mails, the oldest first, and counts
    /// each one; with no `keep` (`serve`, `dev`) it keeps no record of them.
    #[test]
    fn the_capture_keeps_the_last_dropped_mails_only_with_a_keep() {
        use ferrobase_auth::mail::{DropReason, DroppedMail};
        let dropped = |to: &str| DroppedMail { to: Some(to.to_string()), kind: MailKind::Reset, reason: DropReason::Throttled };
        let dir = ferrobase_testlog::private_tempdir();
        let kept = capture(dir.path(), Some(2));
        assert_eq!((kept.kept_dropped(), kept.dropped_count()), (Some(Vec::new()), Some(0)));
        for to in ["a@x.test", "b@x.test", "c@x.test"] {
            kept.dropped(dropped(to));
        }
        assert_eq!(kept.kept_dropped(), Some(vec![dropped("b@x.test"), dropped("c@x.test")]));
        assert_eq!(kept.dropped_count(), Some(3));
        assert!(kept.kept().unwrap().is_empty(), "a dropped mail is no captured mail");

        let other = ferrobase_testlog::private_tempdir();
        let none = capture(other.path(), None);
        none.dropped(dropped("a@x.test"));
        assert_eq!((none.kept_dropped(), none.dropped_count()), (None, None));
    }

    /// Final fix M2: a refusal of either window takes no slot of the other. A total of 2 and package windows of 1.
    #[test]
    fn the_two_windows_take_all_or_none() {
        let (alpha, beta, gamma) =
            (PackageName::parse("alpha").unwrap(), PackageName::parse("beta").unwrap(), PackageName::parse("gamma").unwrap());
        let mut windows = RateWindows::default();
        assert_eq!(windows.take(1_000, &alpha, 2, 1), Ok(()));
        // The package window of alpha refuses: the total keeps its one free slot.
        assert_eq!(windows.take(1_001, &alpha, 2, 1), Err(FullWindow::Package));
        assert_eq!(windows.take(1_002, &beta, 2, 1), Ok(()), "the refusal of alpha took no slot of the total");
        // The total refuses: the window of gamma keeps its one slot.
        assert_eq!(windows.take(1_003, &gamma, 2, 1), Err(FullWindow::Total));
        assert_eq!(windows.take(1_004, &gamma, 3, 1), Ok(()), "the refusal by the total took no slot of gamma");
    }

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
