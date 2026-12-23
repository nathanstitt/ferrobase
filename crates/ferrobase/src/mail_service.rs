//! The mail of one backend (plan 1e-3, ruling 10): one owner of the capture mailer or the SMTP sender, which gives the
//! `Mailer` of auth. No line of this module holds an address, a subject, a text or a password; a send that fails gives
//! the fixed text of `SendError` or `MessageError`.
//!
//! The mail queue of auth does not retry a mail. That is on purpose for a send that gave `Timeout`: the server may have
//! taken the mail late, and a second send would deliver it twice.
use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

use anyhow::{Context as _, anyhow};
use ferrobase_auth::{
    Auth,
    mail::{CaptureMailer, DroppedMail, Mail, MailError, MailKind, Mailer},
};
use ferrobase_data::Clock;
use ferrobase_js::mail::{AppMail, AppMailContent, AppMailFuture, AppMailRefusal, AppMailRequest, AppMailSent};
use ferrobase_mail::Address;
use ferrobase_mail::message::{MessageError, OutgoingMail, Sender, build, parse_address, random_id, subject_is_valid};
use ferrobase_mail::smtp::{Credentials, Lane, SendError, SmtpSender};
use ferrobase_mail::templates::{Rendered, TemplateError, Templates};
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

/// Where the mails of the service go.
#[derive(Clone)]
enum Transport {
    /// The capture file, and the last mails in memory for a start of `ferrobase test-server`.
    Capture(Arc<Captured>),
    /// An SMTP server.
    Smtp(Arc<SmtpParts>),
}

/// The capture mailer, and the last `keep` mails in memory when the start gave a `keep` (plan test-e2e, ruling 10).
///
/// Only a start of `ferrobase test-server` gives a `keep`: the mails hold live links and tokens, so `serve` and `dev`
/// keep none (owner answer 1). Only `/_test/mail` reads them. A new service per open, so a reset empties them.
struct Captured {
    mailer: CaptureMailer,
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
    fn new(mailer: CaptureMailer, keep: Option<usize>) -> Captured {
        let kept = keep.map(|keep| Kept { keep, mails: Mutex::new(VecDeque::new()), dropped: Mutex::default() });
        Captured { mailer, kept }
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

/// The mail of one backend (ruling 10).
pub struct MailService {
    transport: Transport,
    templates: Arc<Templates>,
    settings: MailSettings,
    clock: Arc<dyn Clock>,
    /// The sends of server code in the window of `mail.sendsPerMinute`.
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
    /// `keep` is the number of the last captured mails that the service keeps in memory for `/_test/mail`: only a start of
    /// `ferrobase test-server` gives one ([`crate::test_server::mail_kept`]); `None` keeps none.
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
                Transport::Capture(Arc::new(Captured::new(mailer, keep)))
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
                let outgoing = OutgoingMail { to, reply_to, subject: mail.subject, text: mail.text, html: mail.html };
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

/// A `mail_failed` refusal that is not an SMTP error: one `warn` line with the kind and a fixed reason `code`, and no
/// value of the mail (the same line as a failed SMTP send).
fn failed_mail(code: &'static str, message: impl Into<String>) -> AppMailRefusal {
    tracing::warn!(kind = "app", code, "a mail of server code was not sent");
    refusal("mail_failed", message)
}

fn invalid(message: &str) -> AppMailRefusal {
    refusal("invalid_request", message)
}

/// The refusal for a message that the builder did not build: the fixed text of the error, no value.
fn unbuilt(error: MessageError) -> AppMailRefusal {
    match error {
        MessageError::Build => failed_mail("build", error.to_string()),
        MessageError::Address | MessageError::Name | MessageError::Subject | MessageError::TooLarge => invalid(&error.to_string()),
    }
}

/// The refusal for a send that the SMTP sender failed; the server's own text is never in it.
fn undelivered(error: SendError) -> AppMailRefusal {
    let code = if matches!(error, SendError::Refused { .. }) { "mail_refused" } else { "mail_failed" };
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
                .map_err(|_| failed_mail("render", "the mail template did not render"))?;
            match rendered {
                Ok(Rendered { subject, text, html }) => Ok(Content { subject, text, html }),
                Err(TemplateError::NotFound(name)) => Err(refusal("not_found", TemplateError::NotFound(name).to_string())),
                // The text names the template and the fault, and holds no value of the data (ruling 6).
                Err(error) => Err(invalid(&error.to_string())),
            }
        }
    }
}

/// Hands the mail to the transport. `to` and `reply_to` passed `parse_address`.
async fn dispatch(transport: &Transport, to: Address, reply_to: Option<Address>, content: Content) -> Result<AppMailSent, AppMailRefusal> {
    match transport {
        Transport::Capture(capture) => {
            let capture = capture.clone();
            let mail = Mail {
                to: to.to_string(),
                kind: MailKind::App,
                subject: content.subject,
                text: content.text,
                html: content.html,
                link: None,
                reply_to: reply_to.map(|address| address.to_string()),
            };
            // A write of the capture file blocks, so it runs on a blocking thread.
            let written = ferrobase_log::spawn_blocking(move || capture.send(mail)).await;
            match written {
                Ok(Ok(())) => Ok(AppMailSent { transport: "capture", code: None }),
                Ok(Err(_)) | Err(_) => Err(failed_mail("capture", "the mail could not be captured")),
            }
        }
        Transport::Smtp(parts) => {
            let outgoing = OutgoingMail { to, reply_to, subject: content.subject, text: content.text, html: content.html };
            let id = random_id().ok_or_else(|| failed_mail("random", "the system has no random source"))?;
            let message = build(&parts.from, &outgoing, id).map_err(unbuilt)?;
            match parts.sender.send(Lane::App, message).await {
                Ok(delivered) => Ok(AppMailSent { transport: "smtp", code: Some(delivered.code) }),
                Err(error) => {
                    // The line holds the kind, the code and the SMTP code; never an address, a subject or the text of the server.
                    tracing::warn!(kind = "app", code = error.code(), smtp_code = ?error.smtp_code(), "a mail of server code was not sent");
                    Err(undelivered(error))
                }
            }
        }
    }
}

/// One mail of server code, after the rate check. The order: the addresses, the content, the build, the transport.
async fn deliver(transport: Transport, templates: Arc<Templates>, request: AppMailRequest) -> Result<AppMailSent, AppMailRefusal> {
    let AppMailRequest { to, reply_to, content } = request;
    let to = parse_address(&to).map_err(|_| invalid("to is not one bare address"))?;
    let reply_to = reply_to.as_deref().map(parse_address).transpose().map_err(|_| invalid("replyTo is not one bare address"))?;
    let content = content_of(&templates, content).await?;
    let sent = dispatch(&transport, to, reply_to, content).await?;
    tracing::debug!(kind = "app", transport = sent.transport, "a mail of server code was sent");
    Ok(sent)
}

impl MailService {
    /// Counts one send of server code in the window; the refusal when the window is full.
    fn take_send(&self) -> Result<(), AppMailRefusal> {
        let limit = self.settings.sends_per_minute;
        let taken = self.rate.lock().unwrap_or_else(PoisonError::into_inner).take(self.clock.now_ms(), 1, limit);
        if taken {
            return Ok(());
        }
        Err(refusal("rate_limited", format!("server code sends at most {limit} mails a minute (mail.sendsPerMinute)")))
    }
}

/// The mail of server code (ruling 18 to 20): one bare address, a template that is not a template of auth or a given
/// subject and text, the From of `mail.from`, and the rate of `mail.sendsPerMinute`.
impl AppMail for MailService {
    fn send(&self, request: AppMailRequest) -> AppMailFuture {
        // The rate is checked before the wait for a connection permit, and a send that fails later still counts.
        if let Err(refused) = self.take_send() {
            return Box::pin(std::future::ready(Err(refused)));
        }
        Box::pin(deliver(self.transport.clone(), self.templates.clone(), request))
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
    use super::{Captured, failed_mail, unbuilt};
    use ferrobase_auth::mail::{CaptureMailer, Mail, MailKind};

    fn mail(to: &str) -> Mail {
        Mail {
            to: to.to_string(),
            kind: MailKind::App,
            subject: "s".to_string(),
            text: "t".to_string(),
            html: None,
            link: None,
            reply_to: None,
        }
    }

    /// Ruling 10 of plan test-e2e: with a `keep`, the capture keeps the last `keep` mails in memory, the oldest first, and
    /// each mail is in the capture file too; with no `keep` it keeps none and still writes the file.
    #[test]
    fn the_capture_keeps_the_last_mails_only_with_a_keep() {
        let dir = ferrobase_testlog::private_tempdir();
        let kept = Captured::new(CaptureMailer::new(dir.path()).unwrap(), Some(2));
        for to in ["a@x.test", "b@x.test", "c@x.test"] {
            kept.send(mail(to)).unwrap();
        }
        let tos: Vec<String> = kept.kept().unwrap().into_iter().map(|mail| mail.to).collect();
        assert_eq!(tos, ["b@x.test", "c@x.test"]);
        let file = std::fs::read_to_string(dir.path().join(ferrobase_auth::mail::CAPTURE_FILE)).unwrap();
        assert_eq!(file.lines().count(), 3, "{file}");

        let other = ferrobase_testlog::private_tempdir();
        let none = Captured::new(CaptureMailer::new(other.path()).unwrap(), None);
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
        let kept = Captured::new(CaptureMailer::new(dir.path()).unwrap(), Some(2));
        assert_eq!((kept.kept_dropped(), kept.dropped_count()), (Some(Vec::new()), Some(0)));
        for to in ["a@x.test", "b@x.test", "c@x.test"] {
            kept.dropped(dropped(to));
        }
        assert_eq!(kept.kept_dropped(), Some(vec![dropped("b@x.test"), dropped("c@x.test")]));
        assert_eq!(kept.dropped_count(), Some(3));
        assert!(kept.kept().unwrap().is_empty(), "a dropped mail is no captured mail");

        let other = ferrobase_testlog::private_tempdir();
        let none = Captured::new(CaptureMailer::new(other.path()).unwrap(), None);
        none.dropped(dropped("a@x.test"));
        assert_eq!((none.kept_dropped(), none.dropped_count()), (None, None));
    }

    /// Each `mail_failed` that is no SMTP error is one warn line with the kind and a reason, and no value.
    #[test]
    fn a_failure_that_is_no_smtp_error_is_one_warn_line() {
        let log = ferrobase_testlog::Capturing::start();
        let capture = failed_mail("capture", "the mail could not be captured");
        let build = unbuilt(ferrobase_mail::message::MessageError::Build);
        assert_eq!((capture.code, build.code), ("mail_failed", "mail_failed"));
        let events = log.all();
        assert_eq!(events.len(), 2, "{events:?}");
        for (event, code) in events.iter().zip(["capture", "build"]) {
            assert_eq!(event.level, tracing::Level::WARN);
            assert_eq!((event.field("kind"), event.field("code")), (Some("app"), Some(code)), "{:?}", event.fields);
        }
    }
}
