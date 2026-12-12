//! The mailer (spec 15.1, decision P9): the trait [`Mailer`] and its one implementation in part 1c, the
//! [`CaptureMailer`], which sends nothing. It keeps the last [`KEPT`] mails in memory, for the tests in the process, and
//! adds each mail as one JSON line to `<data>/captured-mail.jsonl` (mode 0600), for the e2e tests and for an operator.
//! A mail holds a live link or token, so its text and its link never go to a log line.
use std::{
    collections::VecDeque,
    fmt,
    fs::{File, OpenOptions},
    io::Write as _,
    os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
    sync::Mutex,
};

use serde::Serialize;

use crate::{AuthError, AuthResult};

/// The name of the file of captured mail in the data directory.
pub const CAPTURE_FILE: &str = "captured-mail.jsonl";

/// The mails that a [`CaptureMailer`] keeps in memory.
pub const KEPT: usize = 100;

/// The workers of the mail queue: each sends one mail at a time (review 22, item 4).
pub const MAIL_WORKERS: usize = 2;

/// The most mails that wait in the queue for a worker; one more is dropped, with the event `mail.dropped`.
pub const MAIL_QUEUE: usize = 100;

/// The most R22 tasks (the lookup and the row) that run on the blocking pool at one time (the ruling after Task 29).
/// A request over it gets the same answer and no task.
pub const OTP_LOOKUPS: usize = 32;

/// The most R22 tasks of one client address (its limit key) at one time, so that one client cannot take each place
/// of [`OTP_LOOKUPS`] and stop the mail of a user (review 28, item 1).
pub const OTP_LOOKUPS_PER_CLIENT: usize = 4;

/// What a mail is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MailKind {
    /// A password reset link.
    Reset,
    /// An email verification link.
    Verify,
    /// The confirmation link of a new address.
    EmailChange,
    /// The notice to the old address of an email change.
    EmailChangeNotice,
    /// The mail to the new address of an email change when another account has that address (spec 14.1).
    EmailInUse,
    /// The notice to the old address that an email change is done (review 22, item 8).
    EmailChanged,
    /// An invite.
    Invite,
    /// The notice of a password change.
    PasswordChanged,
    /// The notice that a recovery code was used.
    RecoveryUsed,
    /// The notice of an MFA reset.
    MfaReset,
    /// The notice of an impersonation.
    ImpersonationNotice,
    /// A sign-in code.
    Otp,
}

/// One mail. Its text and link can hold a secret: [`fmt::Debug`] does not print them.
#[derive(Clone, Serialize)]
pub struct Mail {
    /// The address.
    pub to: String,
    /// What it is for.
    pub kind: MailKind,
    /// The subject.
    pub subject: String,
    /// The plain text.
    pub text: String,
    /// The link, when the flow has a URL template.
    pub link: Option<String>,
}

impl fmt::Debug for Mail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Mail").field("kind", &self.kind).field("subject", &self.subject).finish_non_exhaustive()
    }
}

/// A mail that did not go. The message holds no part of the mail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailError(pub String);

impl fmt::Display for MailError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the mail was not sent: {}", self.0)
    }
}

impl std::error::Error for MailError {}

/// The subject and the plain text of a mail of `kind` (spec 15.1: plain English text in the binary; templates come
/// with part 1e). `issuer` is `auth.issuerName`. `link_or_token` is the link of the kind's URL template, else the bare
/// token, for a kind that carries one (a reset, a verification, an email change, an invite, a sign-in code); a notice
/// does not read it.
#[must_use]
pub fn text_for(kind: MailKind, issuer: &str, link_or_token: &str) -> (String, String) {
    let (subject, text) = match kind {
        MailKind::Reset => (
            "Reset your password",
            format!(
                "Somebody asked to reset the password of your account at {issuer}. To set a new password, use this before it \
                 expires:\n\n{link_or_token}\n\nIf you did not ask for this, do nothing: your password stays."
            ),
        ),
        MailKind::Verify => {
            ("Verify your email address", format!("To verify the email address of your account at {issuer}, use this:\n\n{link_or_token}"))
        }
        MailKind::EmailChange => (
            "Confirm your new email address",
            format!(
                "Somebody asked to change the email address of an account at {issuer} to this address. To confirm the change, \
                 use this before it expires:\n\n{link_or_token}\n\nIf you did not ask for this, do nothing."
            ),
        ),
        MailKind::EmailChangeNotice => (
            "Your email address is changing",
            format!(
                "Somebody asked to change the email address of your account at {issuer} to another address. The change happens \
                 only when the new address confirms it. If you did not ask for this, change your password and sign out \
                 everywhere."
            ),
        ),
        MailKind::EmailInUse => (
            "An account has this address",
            format!(
                "Somebody asked to change the email address of an account at {issuer} to this address, but an account with \
                 this address exists. Nothing was changed. If you did not ask for this, do nothing."
            ),
        ),
        MailKind::EmailChanged => (
            "Your email address changed",
            format!(
                "The email address of your account at {issuer} changed to another address. This address no longer signs \
                 in and gets no more mail of the account. If you did not do this, contact an administrator of {issuer} at \
                 once."
            ),
        ),
        MailKind::Invite => ("You are invited", format!("You are invited to {issuer}. To accept, use this:\n\n{link_or_token}")),
        MailKind::PasswordChanged => (
            "Your password changed",
            format!(
                "The password of your account at {issuer} changed. Each other session of your account ended. If you did not \
                 do this, reset your password at once."
            ),
        ),
        MailKind::RecoveryUsed => ("A recovery code was used", format!("A recovery code of your account at {issuer} was used to sign in.")),
        MailKind::MfaReset => (
            "Your second factor was removed",
            format!("A manager removed the second factor of your account at {issuer}. Each session of your account ended."),
        ),
        MailKind::ImpersonationNotice => {
            ("An administrator signed in as you", format!("An administrator of {issuer} signed in as you to give support."))
        }
        MailKind::Otp => ("Your sign-in code", format!("Your code to sign in to {issuer} is:\n\n{link_or_token}")),
    };
    (subject.to_string(), text)
}

/// The subject and the text of the notice of an impersonation (spec 21): the actor (`actor`, as the notice shows it)
/// and the time of the start (`at`, milliseconds), in UTC.
#[must_use]
pub fn impersonation_notice(issuer: &str, actor: &str, at: i64) -> (String, String) {
    let (subject, _) = text_for(MailKind::ImpersonationNotice, issuer, "");
    let text = format!(
        "An administrator of {issuer}, {actor}, signed in as you at {} to give support. The session ends after at most one \
         hour. If you did not expect this, contact another administrator of {issuer}.",
        utc_minute(at)
    );
    (subject, text)
}

/// The time `at` (milliseconds since 1970) as `YYYY-MM-DD hh:mm UTC` (the proleptic Gregorian calendar).
fn utc_minute(at: i64) -> String {
    let minutes = at.div_euclid(60_000);
    let (days, minute_of_day) = (minutes.div_euclid(24 * 60), minutes.rem_euclid(24 * 60));
    // Civil from days (H. Hinnant): the year, the month and the day of a day count from 1970-01-01.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02} UTC", minute_of_day / 60, minute_of_day % 60)
}

/// Sends mail. A flow that sends calls it after its answer is decided; a failure is a log line, not an error of the
/// flow (spec 15.1).
pub trait Mailer: Send + Sync {
    /// Sends `mail`.
    ///
    /// # Errors
    ///
    /// [`MailError`] when the mail did not go.
    fn send(&self, mail: Mail) -> Result<(), MailError>;
}

/// The mailer of part 1c: it captures each mail and sends none.
pub struct CaptureMailer {
    path: PathBuf,
    state: Mutex<(VecDeque<Mail>, File)>,
}

impl fmt::Debug for CaptureMailer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CaptureMailer").field("path", &self.path).finish_non_exhaustive()
    }
}

impl CaptureMailer {
    /// The mailer that appends to `<data>/captured-mail.jsonl`. It makes the file with mode 0600, or sets an existing
    /// file to 0600, and logs a warning: mail is captured, not sent.
    ///
    /// # Errors
    ///
    /// `storage` when the file cannot be opened or its mode cannot be set.
    pub fn new(data: &Path) -> AuthResult<CaptureMailer> {
        let path = data.join(CAPTURE_FILE);
        let failed =
            |what: &str, error: std::io::Error| AuthError::storage(format!("the file {} cannot be {what}: {error}", path.display()));
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits())
            .open(&path)
            .map_err(|error| failed("opened", error))?;
        // The mode of `open` applies only to a new file.
        file.set_permissions(std::fs::Permissions::from_mode(0o600)).map_err(|error| failed("set to mode 0600", error))?;
        tracing::warn!(
            file = %path.display(),
            "mail is captured, not sent: each mail goes to this file, which holds live links and tokens"
        );
        Ok(CaptureMailer { path, state: Mutex::new((VecDeque::with_capacity(KEPT), file)) })
    }

    /// The last [`KEPT`] mails, the oldest first.
    #[must_use]
    pub fn last(&self) -> Vec<Mail> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner).0.iter().cloned().collect()
    }
}

impl Mailer for CaptureMailer {
    fn send(&self, mail: Mail) -> Result<(), MailError> {
        let mut line = serde_json::to_vec(&mail).map_err(|error| MailError(format!("the mail is not JSON: {error}")))?;
        line.push(b'\n');
        let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (kept, file) = &mut *state;
        file.write_all(&line).map_err(|error| MailError(format!("the capture file cannot be written: {error}")))?;
        if kept.len() == KEPT {
            kept.pop_front();
        }
        kept.push_back(mail);
        Ok(())
    }
}
