//! The settings of mail (plan ruling 11, 12, 19): the keys `mail.*`. `mail.smtp.password` is a secret key: it is never
//! read here, never in the configuration file and never in a message. A refusal names the key, its source and the
//! rule; it never holds the value of `from`, `replyTo`, `host` or `username`.
use std::time::Duration;

use anyhow::{anyhow, bail};
use ferrobase_config::{KeySpec, Layers, Level, Place, Registry, Source};
use ferrobase_mail::message::{parse_address, parse_mailbox};
use ferrobase_mail::smtp::{Roots, Security, SmtpConfig, host_fault, is_loopback_host};

use crate::serve_settings::{scalar, whole};
use crate::stored_settings::{CheckReason, key_fault};

const MAX_USERNAME_BYTES: usize = 255;
const MAX_TIMEOUT_SECONDS: u64 = 300;
const MAX_POOL: u64 = 64;
const MAX_SENDS_PER_MINUTE: u64 = 10_000;
/// The highest value of `mail.maxRecipients`: the most recipients (to, cc and bcc) of one `mail.send`.
pub const MAX_RECIPIENTS_CEILING: u32 = 500;
/// The highest value of `mail.maxAttachments`: the most attachments of one `mail.send`.
pub const MAX_ATTACHMENTS_CEILING: u32 = 50;
/// The highest value of `mail.maxAttachmentBytes`: the most decoded bytes of all attachments of one `mail.send`.
pub const MAX_ATTACHMENT_BYTES_CEILING: u64 = 26_214_400;
/// The highest value of `mail.maxMessageBytes`: the most bytes of one encoded message of `mail.send`.
pub const MAX_MESSAGE_BYTES_CEILING: u64 = 36_700_160;
/// The lowest value of `mail.maxMessageBytes` (1 MiB, plan ruling C5).
const MIN_MESSAGE_BYTES: u64 = 1_048_576;

/// A key of mail: of the org, as each org sends its own mail.
const fn mail_key(key: &'static str, place: Place) -> KeySpec {
    KeySpec { key, place, repeat: false, level: Level::Org }
}

/// How the mail leaves the process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailTransport {
    /// Each mail goes to the capture file.
    Capture,
    /// Each mail goes to an SMTP server.
    Smtp,
}

/// The settings of mail. `Debug` holds no address, host or user name.
#[derive(Clone, PartialEq, Eq)]
pub struct MailSettings {
    /// `mail.transport`: `capture` (the default) or `smtp`.
    pub transport: MailTransport,
    /// `mail.from`: the sender, `user@domain` or `Name <user@domain>`.
    pub from: Option<String>,
    /// `mail.replyTo`: one bare address.
    pub reply_to: Option<String>,
    /// `mail.smtp.host`.
    pub host: Option<String>,
    /// `mail.smtp.port`: 465 for `tls` and 587 for the others when no layer gives it.
    pub port: u16,
    /// `mail.smtp.security`.
    pub security: Security,
    /// `mail.smtp.username`.
    pub username: Option<String>,
    /// `mail.smtp.timeoutSeconds`.
    pub timeout_seconds: u64,
    /// `mail.smtp.pool`: the most SMTP connections open at once (server code gets at most `max(1, pool - 1)`).
    pub pool: usize,
    /// `mail.sendsPerMinute`: the mails of server code (`mail.send` calls) of the whole server in one minute.
    pub sends_per_minute: u32,
    /// `mail.packageSendsPerMinute` when a layer gives it: the mails of one package in one minute. `None`: the value is
    /// derived from `sends_per_minute` (see [`MailSettings::package_limit`]).
    pub package_sends_per_minute: Option<u32>,
    /// `mail.maxRecipients`: the most recipients (to, cc and bcc) of one `mail.send`.
    pub max_recipients: u32,
    /// `mail.maxAttachments`: the most attachments of one `mail.send`.
    pub max_attachments: u32,
    /// `mail.maxAttachmentBytes`: the most decoded bytes of all attachments of one `mail.send`.
    pub max_attachment_bytes: u64,
    /// `mail.maxMessageBytes`: the most bytes of one encoded message of `mail.send`.
    pub max_message_bytes: u64,
}

impl std::fmt::Debug for MailSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MailSettings")
            .field("transport", &self.transport)
            .field("port", &self.port)
            .field("security", &self.security)
            .field("timeout_seconds", &self.timeout_seconds)
            .field("pool", &self.pool)
            .field("sends_per_minute", &self.sends_per_minute)
            .field("package_sends_per_minute", &self.package_sends_per_minute)
            .field("max_recipients", &self.max_recipients)
            .field("max_attachments", &self.max_attachments)
            .field("max_attachment_bytes", &self.max_attachment_bytes)
            .field("max_message_bytes", &self.max_message_bytes)
            .finish_non_exhaustive()
    }
}

impl Default for MailSettings {
    fn default() -> Self {
        MailSettings {
            transport: MailTransport::Capture,
            from: None,
            reply_to: None,
            host: None,
            port: 587,
            security: Security::StartTls,
            username: None,
            timeout_seconds: 30,
            pool: 2,
            sends_per_minute: 60,
            package_sends_per_minute: None,
            max_recipients: 50,
            max_attachments: 10,
            max_attachment_bytes: 10_485_760,
            max_message_bytes: 20_971_520,
        }
    }
}

/// The one text of `key`, with its source.
fn text_of(layers: &Layers, registry: &Registry, key: &str) -> anyhow::Result<Option<(String, Source)>> {
    scalar(layers, registry, key)
}

/// A refusal with the key, the source and the rule, and no value.
fn refusal(key: &str, source: &Source, rule: &str) -> anyhow::Error {
    key_fault(key, CheckReason::NotValid, format!("the setting {key} ({}): {rule}", source.describe(key)))
}

impl MailSettings {
    /// The mails of one package in one minute: `mail.packageSendsPerMinute` when a layer gives it, else half of
    /// `mail.sendsPerMinute`, rounded down, and at least 1 (final fix M2, owner ruling).
    #[must_use]
    pub fn package_limit(&self) -> u32 {
        self.package_sends_per_minute.unwrap_or((self.sends_per_minute / 2).max(1))
    }

    /// The keys `mail.*`: fifteen deployment values and the secret `mail.smtp.password`.
    pub const KEYS: &'static [KeySpec] = &[
        mail_key("mail.transport", Place::Deployment),
        mail_key("mail.from", Place::Deployment),
        mail_key("mail.maxAttachmentBytes", Place::Deployment),
        mail_key("mail.maxAttachments", Place::Deployment),
        mail_key("mail.maxMessageBytes", Place::Deployment),
        mail_key("mail.maxRecipients", Place::Deployment),
        mail_key("mail.replyTo", Place::Deployment),
        mail_key("mail.smtp.host", Place::Deployment),
        mail_key("mail.smtp.port", Place::Deployment),
        mail_key("mail.smtp.security", Place::Deployment),
        mail_key("mail.smtp.username", Place::Deployment),
        mail_key("mail.smtp.password", Place::Secret),
        mail_key("mail.smtp.timeoutSeconds", Place::Deployment),
        mail_key("mail.smtp.pool", Place::Deployment),
        mail_key("mail.sendsPerMinute", Place::Deployment),
        mail_key("mail.packageSendsPerMinute", Place::Deployment),
    ];

    /// The settings from the layers: a key that no layer gives has its default.
    ///
    /// # Errors
    /// A value that the rules refuse; the message names the key, the source and the rule, and holds no value of
    /// `from`, `replyTo`, `host` or `username`.
    pub fn resolve(layers: &Layers, registry: &Registry) -> anyhow::Result<MailSettings> {
        let defaults = MailSettings::default();
        let transport = text_of(layers, registry, "mail.transport")?;
        let transport_kind = match &transport {
            None => MailTransport::Capture,
            Some((text, _)) if text == "capture" => MailTransport::Capture,
            Some((text, _)) if text == "smtp" => MailTransport::Smtp,
            Some((_, source)) => return Err(refusal("mail.transport", source, "must be capture or smtp")),
        };
        let security = match text_of(layers, registry, "mail.smtp.security")? {
            None => (defaults.security, None),
            Some((text, source)) => match text.as_str() {
                "starttls" => (Security::StartTls, Some(source)),
                "tls" => (Security::Tls, Some(source)),
                "none" => (Security::None, Some(source)),
                _ => return Err(refusal("mail.smtp.security", &source, "must be starttls, tls or none")),
            },
        };
        let from = match text_of(layers, registry, "mail.from")? {
            None => None,
            Some((text, source)) => {
                parse_mailbox(&text).map_err(|_| refusal("mail.from", &source, "must be user@domain or Name <user@domain>, in ASCII"))?;
                Some(text)
            }
        };
        let reply_to = match text_of(layers, registry, "mail.replyTo")? {
            None => None,
            Some((text, source)) => {
                parse_address(&text).map_err(|_| refusal("mail.replyTo", &source, "must be one address user@domain, in ASCII"))?;
                Some(text)
            }
        };
        let host = match text_of(layers, registry, "mail.smtp.host")? {
            None => None,
            Some((text, source)) => {
                if let Some(rule) = host_fault(&text) {
                    return Err(refusal("mail.smtp.host", &source, rule));
                }
                if security.0 == Security::None && !is_loopback_host(&text) {
                    let source = security.1.as_ref().unwrap_or(&source);
                    return Err(refusal("mail.smtp.security", source, "none is only for a loopback host (localhost, 127.0.0.0/8 or ::1)"));
                }
                Some(text)
            }
        };
        let username = match text_of(layers, registry, "mail.smtp.username")? {
            None => None,
            Some((text, source)) => {
                if text.is_empty() || text.len() > MAX_USERNAME_BYTES || text.chars().any(char::is_control) {
                    return Err(refusal("mail.smtp.username", &source, "must be 1 to 255 bytes with no control character"));
                }
                Some(text)
            }
        };
        let port = match whole(layers, registry, "mail.smtp.port", 1, u64::from(u16::MAX))? {
            Some((value, _)) => u16::try_from(value)?,
            None if security.0 == Security::Tls => 465,
            None => defaults.port,
        };
        let timeout_seconds = whole(layers, registry, "mail.smtp.timeoutSeconds", 1, MAX_TIMEOUT_SECONDS)?
            .map_or(defaults.timeout_seconds, |(value, _)| value);
        let pool =
            whole(layers, registry, "mail.smtp.pool", 1, MAX_POOL)?.map_or(Ok(defaults.pool), |(value, _)| usize::try_from(value))?;
        let sends_per_minute = whole(layers, registry, "mail.sendsPerMinute", 1, MAX_SENDS_PER_MINUTE)?
            .map_or(Ok(defaults.sends_per_minute), |(value, _)| u32::try_from(value))?;
        let package_sends_per_minute = whole(layers, registry, "mail.packageSendsPerMinute", 1, MAX_SENDS_PER_MINUTE)?
            .map(|(value, _)| u32::try_from(value))
            .transpose()?;
        let max_recipients = whole(layers, registry, "mail.maxRecipients", 1, u64::from(MAX_RECIPIENTS_CEILING))?
            .map_or(Ok(defaults.max_recipients), |(value, _)| u32::try_from(value))?;
        let max_attachments = whole(layers, registry, "mail.maxAttachments", 0, u64::from(MAX_ATTACHMENTS_CEILING))?
            .map_or(Ok(defaults.max_attachments), |(value, _)| u32::try_from(value))?;
        let max_attachment_bytes = whole(layers, registry, "mail.maxAttachmentBytes", 0, MAX_ATTACHMENT_BYTES_CEILING)?
            .map_or(defaults.max_attachment_bytes, |(value, _)| value);
        let max_message_bytes = whole(layers, registry, "mail.maxMessageBytes", MIN_MESSAGE_BYTES, MAX_MESSAGE_BYTES_CEILING)?
            .map_or(defaults.max_message_bytes, |(value, _)| value);
        if let (MailTransport::Smtp, Some((_, source))) = (transport_kind, &transport) {
            let required = |key: &str, present: bool| {
                if present {
                    Ok(())
                } else {
                    let message =
                        format!("the setting {key} is required when mail.transport is smtp ({})", source.describe("mail.transport"));
                    Err(key_fault(key, CheckReason::NeedsOtherKey, message))
                }
            };
            required("mail.from", from.is_some())?;
            required("mail.smtp.host", host.is_some())?;
        }
        Ok(MailSettings {
            transport: transport_kind,
            from,
            reply_to,
            host,
            port,
            security: security.0,
            username,
            timeout_seconds,
            pool,
            sends_per_minute,
            package_sends_per_minute,
            max_recipients,
            max_attachments,
            max_attachment_bytes,
            max_message_bytes,
        })
    }

    /// The config of the sender; `hello` is the host of the public URL.
    ///
    /// # Errors
    /// The transport is `capture`, there is no host, or a value fails the checks of the sender.
    pub fn smtp_config(&self, hello: &str) -> anyhow::Result<SmtpConfig> {
        if self.transport == MailTransport::Capture {
            bail!("the mail transport is capture");
        }
        let Some(host) = self.host.clone() else {
            let message = "the setting mail.smtp.host is required when mail.transport is smtp".to_string();
            return Err(key_fault("mail.smtp.host", CheckReason::NeedsOtherKey, message));
        };
        let config = SmtpConfig {
            host,
            port: self.port,
            security: self.security,
            username: self.username.clone(),
            timeout: Duration::from_secs(self.timeout_seconds),
            pool: self.pool,
            hello: hello.to_owned(),
            roots: Roots::Webpki,
        };
        config.check().map_err(|message| anyhow!(message))?;
        Ok(config)
    }
}
