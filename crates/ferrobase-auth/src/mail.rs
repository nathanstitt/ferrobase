//! The mailer (spec 15.1, decision P9): the trait [`Mailer`] and its one implementation in part 1c, the
//! [`CaptureMailer`], which sends nothing. It adds each mail as one JSON line to `<data>/captured-mail.jsonl` (mode
//! 0600), for the e2e tests and for an operator. With the feature `test-support` it also keeps the last `KEPT` mails
//! in memory, for the tests in the process; a server keeps none.
//! A mail holds a live link or token, so its text and its link never go to a log line.
#[cfg(feature = "test-support")]
use std::collections::VecDeque;
use std::{
    collections::BTreeMap,
    fmt,
    fs::{File, OpenOptions},
    io::Write as _,
    os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
    sync::Mutex,
};

use ferrobase_mail::templates::Fixed;
use serde::Serialize;
use zeroize::Zeroizing;

use crate::{AuthError, AuthResult};

/// The name of the file of captured mail in the data directory.
pub const CAPTURE_FILE: &str = "captured-mail.jsonl";

/// The mails that a [`CaptureMailer`] keeps in memory, with the feature `test-support`.
#[cfg(feature = "test-support")]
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
    /// A mail of server code (not a mail of auth).
    App,
}

impl MailKind {
    /// The name of the kind: its serde name, and the name of its template.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            MailKind::Reset => "reset",
            MailKind::Verify => "verify",
            MailKind::EmailChange => "email_change",
            MailKind::EmailChangeNotice => "email_change_notice",
            MailKind::EmailInUse => "email_in_use",
            MailKind::EmailChanged => "email_changed",
            MailKind::Invite => "invite",
            MailKind::PasswordChanged => "password_changed",
            MailKind::RecoveryUsed => "recovery_used",
            MailKind::MfaReset => "mfa_reset",
            MailKind::ImpersonationNotice => "impersonation_notice",
            MailKind::Otp => "otp",
            MailKind::App => "app",
        }
    }
}

/// The sample values of each default template: every value of ruling 8 is a text, and `minutes` is 30. A file of the
/// app that replaces a default is rendered with them at the load.
fn sample() -> serde_json::Value {
    MailValues {
        link: Some("https://example.test/link".to_string()),
        token: Some(Zeroizing::new("sample-token".to_string())),
        code: Some(Zeroizing::new("123456".to_string())),
        minutes: Some(30),
        user_name: Some("Sample User".to_string()),
        actor: Some("Sample Actor".to_string()),
        at: Some("1970-01-01 00:00 UTC".to_string()),
    }
    .json("Example")
}

/// A default template: its name is the name of its kind, its text is the file `mail_templates/<name>.txt`.
macro_rules! fixed {
    ($name:literal) => {
        Fixed { name: $name, text: include_str!(concat!("mail_templates/", $name, ".txt")), sample }
    };
}

/// One list of the kinds of auth makes both `MailKind::AUTH` and `AUTH_TEMPLATES`, so they cannot differ.
macro_rules! auth_kinds {
    ($($kind:ident => $name:literal),* $(,)?) => {
        impl MailKind {
            /// The kinds of auth: each kind but `App`. Each has a fixed template of its [`MailKind::name`].
            pub const AUTH: &'static [MailKind] = &[$(MailKind::$kind),*];
        }

        /// The default templates of the kinds of auth (ruling 8), with their sample values.
        pub const AUTH_TEMPLATES: &[Fixed] = &[$(fixed!($name)),*];
    };
}

auth_kinds! {
    Reset => "reset",
    Verify => "verify",
    EmailChange => "email_change",
    EmailChangeNotice => "email_change_notice",
    EmailInUse => "email_in_use",
    EmailChanged => "email_changed",
    Invite => "invite",
    PasswordChanged => "password_changed",
    RecoveryUsed => "recovery_used",
    MfaReset => "mfa_reset",
    ImpersonationNotice => "impersonation_notice",
    Otp => "otp",
}

/// The values of a template of auth (ruling 8). A value that a kind does not have is none. [`fmt::Debug`] prints no
/// value: a link, a token and a code are secrets.
#[derive(Clone, Default)]
pub struct MailValues {
    /// The link of the token, when the flow has a URL template.
    pub link: Option<String>,
    /// The bare token.
    pub token: Option<Zeroizing<String>>,
    /// The sign-in code.
    pub code: Option<Zeroizing<String>>,
    /// The minutes that the link or the code lives.
    pub minutes: Option<i64>,
    /// The name of the user.
    pub user_name: Option<String>,
    /// The actor of an impersonation, as the notice shows it.
    pub actor: Option<String>,
    /// The time of an impersonation, as the notice shows it.
    pub at: Option<String>,
}

/// A mail that is not rendered yet: the kind, the address, the values and the link. The mail queue renders it.
pub struct MailDraft {
    /// The kind of the mail.
    pub kind: MailKind,
    /// The address.
    pub to: String,
    /// The values of the template.
    pub values: MailValues,
    /// The link of the mail line.
    pub link: Option<String>,
}

impl fmt::Debug for MailDraft {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MailDraft").field("kind", &self.kind).finish_non_exhaustive()
    }
}

impl fmt::Debug for MailValues {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MailValues").finish_non_exhaustive()
    }
}

impl MailValues {
    /// The values as the object that a template reads: `issuer`, `link`, `token`, `code`, `minutes`, `user.name`,
    /// `actor` and `at`; a value that is none is null, but `user.name` is an empty text (a greeting with no name reads
    /// better than "none"). The returned object holds the token and the code as plain text: it lives for one render.
    #[must_use]
    pub fn json(&self, issuer: &str) -> serde_json::Value {
        serde_json::json!({
            "issuer": issuer,
            "link": self.link,
            "token": self.token.as_deref().map(String::as_str),
            "code": self.code.as_deref().map(String::as_str),
            "minutes": self.minutes,
            "user": {"name": self.user_name.as_deref().unwrap_or("")},
            "actor": self.actor,
            "at": self.at,
        })
    }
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
    /// The HTML part, when the template has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,
    /// The link, when the flow has a URL template.
    pub link: Option<String>,
    /// The address for a reply, when the sender of a mail of server code gave one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    /// The name of the reply address, when the sender of a mail of server code gave one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_to_name: Option<String>,
    /// Each recipient of a mail of server code (`bcc` is the envelope only); `to` above is the first `to` address.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recipients: Option<CapturedRecipients>,
    /// The name that replaces the name of `mail.from`, in a mail of server code.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_name: Option<String>,
    /// The headers of a mail of server code: `Auto-Submitted`, `X-Ferrobase-Origin` and the one app header, if any.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// The attachments of a mail of server code: what they are, never their content.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<CapturedAttachment>,
}

impl Mail {
    /// A mail of auth: one address, and none of the fields of a mail of server code.
    #[must_use]
    pub fn auth(to: String, kind: MailKind, subject: String, text: String, html: Option<String>, link: Option<String>) -> Mail {
        Mail {
            to,
            kind,
            subject,
            text,
            html,
            link,
            reply_to: None,
            reply_to_name: None,
            recipients: None,
            from_name: None,
            headers: BTreeMap::new(),
            attachments: Vec::new(),
        }
    }
}

/// The recipients of a captured mail of server code. `Debug` prints the counts only.
#[derive(Clone, Serialize)]
pub struct CapturedRecipients {
    /// The `To` recipients.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub to: Vec<CapturedAddress>,
    /// The `Cc` recipients.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cc: Vec<CapturedAddress>,
    /// The `Bcc` recipients: the envelope only, never a header.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub bcc: Vec<CapturedAddress>,
}

impl fmt::Debug for CapturedRecipients {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CapturedRecipients").field("to", &self.to.len()).field("cc", &self.cc.len()).field("bcc", &self.bcc.len()).finish()
    }
}

/// One captured recipient: an address and an optional name. `Debug` prints no value.
#[derive(Clone, Serialize)]
pub struct CapturedAddress {
    /// The address.
    pub address: String,
    /// The display name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl fmt::Debug for CapturedAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CapturedAddress").field("name", &self.name.is_some()).finish_non_exhaustive()
    }
}

/// One captured attachment: its filename, its type, its length and the lower-hex SHA-256 of its bytes, never the
/// bytes. `Debug` prints the length only.
#[derive(Clone, Serialize)]
pub struct CapturedAttachment {
    /// The filename.
    pub name: String,
    /// The content type (the key `type` of the capture line).
    #[serde(rename = "type")]
    pub content_type: String,
    /// The number of bytes.
    pub bytes: u64,
    /// The SHA-256 of the bytes, in lower-case hex.
    pub sha256: String,
}

impl fmt::Debug for CapturedAttachment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CapturedAttachment").field("bytes", &self.bytes).finish_non_exhaustive()
    }
}

impl fmt::Debug for Mail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The subject of a mail of server code is the data of the app: the kind only.
        f.debug_struct("Mail").field("kind", &self.kind).finish_non_exhaustive()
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

/// The time `at` (milliseconds since 1970) as `YYYY-MM-DD hh:mm UTC` (the proleptic Gregorian calendar).
pub(crate) fn utc_minute(at: i64) -> String {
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

    /// The name of the transport, for a log line (`capture` or `smtp`): a fixed word, never a host.
    fn transport(&self) -> &'static str {
        "capture"
    }

    /// Notes a mail that auth did not send and that no error reports (plan test-e2e, Task 5c), for each
    /// [`DropReason`]: a throttle stopped it, no user can take it, the mail queue was full, R22 got no task, the
    /// templates did not render it, or the lookup after the answer failed. It runs on the thread of the flow, before or
    /// after its answer, and never changes that answer. Only the mail service of `ferrobase test-server` keeps a record;
    /// each other mailer ignores it.
    fn dropped(&self, _mail: DroppedMail) {}
}

/// A mail that auth did not send, and no error reports it ([`Mailer::dropped`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DroppedMail {
    /// The address that the mail would have gone to, in its normal form; `None` when the request named no valid one, or
    /// the user has no address.
    pub to: Option<String>,
    /// What the mail was for.
    pub kind: MailKind,
    /// Why it did not go.
    pub reason: DropReason,
}

/// Why auth did not send a mail ([`DroppedMail`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DropReason {
    /// A limit of class M (spec 14.2): the client address, or the target address in the last hour.
    Throttled,
    /// No user can take the mail at this address (none has it, or the user is disabled or has no way to sign in): R13 and
    /// R22 then send none, and their answer does not show it (spec 14.1). Also a request that named no valid address,
    /// and an R15, or an R41 or R45 with `sendMail` and no `sendTo`, of a user with no address (`to` is `None`).
    UnknownTarget,
    /// The mail queue was full ([`MAIL_QUEUE`]): the job was not queued.
    QueueFull,
    /// R22 got no task: the bound of the lookups ([`OTP_LOOKUPS`], [`OTP_LOOKUPS_PER_CLIENT`]) was reached.
    LookupBound,
    /// The templates did not render the mail.
    RenderFailed,
    /// The lookup of R13 or R22, after the answer, failed (a storage error or a failure of the random source): no mail
    /// went.
    Failed,
}

/// The bytes of one read of [`CaptureMailer::tail`].
const TAIL_BLOCK: u64 = 64 * 1024;

/// An `InvalidData` error with a fixed text.
fn invalid(text: &'static str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, text)
}

/// The mailer of part 1c: it captures each mail and sends none.
pub struct CaptureMailer {
    path: PathBuf,
    file: Mutex<File>,
    /// The last mails, for the tests in the process. A server keeps none: it would hold live links and tokens in memory.
    #[cfg(feature = "test-support")]
    kept: Mutex<VecDeque<Mail>>,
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
        Ok(CaptureMailer {
            path,
            file: Mutex::new(file),
            #[cfg(feature = "test-support")]
            kept: Mutex::new(VecDeque::with_capacity(KEPT)),
        })
    }

    /// The last `limit` lines of the capture file as JSON values, the oldest first. It opens the file read-only with
    /// `O_NOFOLLOW` and scans it in blocks from its end backward, until it has `limit` complete lines or has scanned the last
    /// `max_bytes` bytes; then it reads that window into one buffer. It never reads the whole file. A line cut at `max_bytes`
    /// is left out. It holds the file lock of `send` for the scan and the read (not for the parse), so it never reads half
    /// of a line that a writer of this process is adding. That lock does not exclude another process (a `ferrobase auth`
    /// command on the same data directory): a half line from one fails closed as a line that is not JSON. It opens the path
    /// again for each call, so a file that replaced the capture file is read as it is found. It blocks: call it on a
    /// blocking thread.
    ///
    /// # Errors
    ///
    /// The file cannot be opened (a symlink in its place too) or read; a line that it gives, or the line that it reads
    /// toward, is over `max_line` bytes; a line is not JSON (`InvalidData`). The error holds no text of a mail.
    pub fn tail(&self, limit: usize, max_bytes: u64, max_line: u64) -> std::io::Result<Vec<serde_json::Value>> {
        use std::os::unix::fs::FileExt as _;
        if limit == 0 {
            return Ok(Vec::new());
        }
        let (read, first_complete) = {
            let _writer = self.file.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let file = OpenOptions::new().read(true).custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits()).open(&self.path)?;
            let len = file.metadata()?.len();
            let floor = len.saturating_sub(max_bytes);
            let mut start = len;
            // The line ends in `start..len` (the end of the file counts as one when the last line has no newline), and the
            // bytes before the first of those ends.
            let mut ends = 0_usize;
            let mut open = 0_u64;
            let mut block = Vec::<u8>::new();
            // `limit` lines are complete once `limit + 1` ends are scanned (the first end closes a line that may be cut).
            while start > floor && ends <= limit {
                let size = (start - floor).min(TAIL_BLOCK);
                let at_end = start == len;
                start -= size;
                block.resize(usize::try_from(size).map_err(|_| invalid("a block of the capture file is too large"))?, 0);
                file.read_exact_at(&mut block, start)?;
                if at_end && block.last() != Some(&b'\n') {
                    ends += 1;
                }
                for &byte in block.iter().rev() {
                    if byte == b'\n' {
                        ends += 1;
                        open = 0;
                    } else {
                        open += 1;
                    }
                }
                if ends <= limit && open > max_line {
                    return Err(invalid("a line of the capture file is over the longest line that it reads"));
                }
            }
            // The first line is complete when it starts the file or follows a newline.
            let first_complete = start == 0 || {
                let mut before = [0_u8; 1];
                file.read_exact_at(&mut before, start - 1)?;
                before[0] == b'\n'
            };
            let mut read = vec![0_u8; usize::try_from(len - start).map_err(|_| invalid("the window of the capture file is too large"))?];
            file.read_exact_at(&mut read, start)?;
            (read, first_complete)
        };
        if read.is_empty() {
            return Ok(Vec::new());
        }
        let mut lines: Vec<&[u8]> = read.split(|&byte| byte == b'\n').collect();
        if read.last() == Some(&b'\n') {
            lines.pop();
        }
        if !first_complete && !lines.is_empty() {
            lines.remove(0);
        }
        let from = lines.len().saturating_sub(limit);
        lines[from..]
            .iter()
            .map(|line| {
                if !u64::try_from(line.len()).is_ok_and(|len| len <= max_line) {
                    return Err(invalid("a line of the capture file is over the longest line that it reads"));
                }
                serde_json::from_slice(line).map_err(|_| invalid("a line of the capture file is not JSON"))
            })
            .collect()
    }

    /// The last [`KEPT`] mails, the oldest first.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn last(&self) -> Vec<Mail> {
        self.kept.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter().cloned().collect()
    }
}

impl Mailer for CaptureMailer {
    fn send(&self, mail: Mail) -> Result<(), MailError> {
        let mut line = serde_json::to_vec(&mail).map_err(|error| MailError(format!("the mail is not JSON: {error}")))?;
        line.push(b'\n');
        let mut file = self.file.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        file.write_all(&line).map_err(|error| MailError(format!("the capture file cannot be written: {error}")))?;
        #[cfg(feature = "test-support")]
        {
            let mut kept = self.kept.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if kept.len() == KEPT {
                kept.pop_front();
            }
            kept.push_back(mail);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The captured fields of a mail of server code, with a marker value in each: `Debug` prints no value, and a mail
    /// of auth (`Mail::auth`) serializes none of the new fields, so its capture line does not change.
    #[test]
    fn debug_prints_no_captured_value_and_a_mail_of_auth_adds_no_field() {
        let address = CapturedAddress { address: "mk-address".to_owned(), name: Some("mk-name".to_owned()) };
        let recipients = CapturedRecipients { to: vec![address.clone()], cc: vec![address.clone()], bcc: vec![address.clone()] };
        let attachment =
            CapturedAttachment { name: "mk-file".to_owned(), content_type: "mk-type".to_owned(), bytes: 2, sha256: "mk-sha".to_owned() };
        let mut mail = Mail::auth("mk-to".to_owned(), MailKind::App, "mk-subject".to_owned(), "mk-text".to_owned(), None, None);
        mail.reply_to_name = Some("mk-reply".to_owned());
        mail.from_name = Some("mk-from".to_owned());
        mail.headers.insert("X-Ferrobase-Origin".to_owned(), "package/mkpackage".to_owned());
        mail.recipients = Some(recipients.clone());
        mail.attachments = vec![attachment.clone()];
        for text in [format!("{address:?}"), format!("{recipients:?}"), format!("{attachment:?}"), format!("{mail:?}")] {
            assert!(!text.contains("mk"), "{text}");
        }
        let auth = Mail::auth("a@b.example".to_owned(), MailKind::Reset, "s".to_owned(), "t".to_owned(), None, None);
        let keys: std::collections::BTreeSet<String> = serde_json::to_value(&auth).unwrap().as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys, ["to", "kind", "subject", "text", "link"].into_iter().map(str::to_owned).collect());
    }
}
