//! The mail of one backend (plan 1e-3, ruling 10): one owner of the capture mailer or the SMTP sender, which gives the
//! `Mailer` of auth. No line of this module holds an address, a subject, a text or a password; a send that fails gives
//! the fixed text of `SendError` or `MessageError`.
//!
//! The mail queue of auth does not retry a mail. That is on purpose for a send that gave `Timeout`: the server may have
//! taken the mail late, and a second send would deliver it twice.
use std::path::Path;
use std::sync::{Arc, OnceLock, Weak};

use anyhow::{Context as _, anyhow};
use ferrobase_auth::{
    Auth,
    mail::{CaptureMailer, Mail, MailError, Mailer},
};
use ferrobase_data::Clock;
use ferrobase_mail::message::{OutgoingMail, Sender, build, parse_address, random_id};
use ferrobase_mail::smtp::{Credentials, Lane, SendError, SmtpSender};
use ferrobase_mail::templates::Templates;
use zeroize::Zeroizing;

use crate::mail_settings::{MailSettings, MailTransport};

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
enum Transport {
    /// The capture file and the last mails in memory.
    Capture(Arc<CaptureMailer>),
    /// An SMTP server.
    Smtp(Box<SmtpParts>),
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
            MailTransport::Capture => Transport::Capture(Arc::new(CaptureMailer::new(data).map_err(|error| anyhow!(error.message))?)),
            MailTransport::Smtp => {
                let config = settings.smtp_config(hello)?;
                let from = settings.from.as_deref().context("the setting mail.from is required when mail.transport is smtp")?;
                let from =
                    Sender::new(from, settings.reply_to.as_deref()).map_err(|error| anyhow!("mail.from or mail.replyTo: {error}"))?;
                let sender = SmtpSender::start(config, credentials).map_err(|message| anyhow!(message))?;
                Transport::Smtp(Box::new(SmtpParts { sender, from }))
            }
        };
        Ok(Arc::new(MailService { transport, templates, settings: settings.clone(), clock }))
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
