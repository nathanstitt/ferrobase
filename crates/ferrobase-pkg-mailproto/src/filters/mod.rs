//! The filter chain of an inbound message (spec 14.1; plan mail-3 rulings 14-17): the built-in filter
//! ([`builtin::score_message`]), then ClamAV ([`clamav`]), rspamd ([`rspamd`]) and the `mailproto.filters` registry.
//! Each step gets the result of the steps before it, and a step can end the chain. The thresholds `junkScore` and
//! `rejectScore` apply after the last step ([`apply_thresholds`]).

pub mod builtin;
pub mod clamav;
pub mod registry;
pub mod rspamd;

use crate::auth_results::AuthResults;
use crate::dnsbl::DnsblResult;
use crate::instance::MailInstance;
use crate::model::Verdict;
use crate::settings::{FailureAction, MailSettings};
use crate::smtp::Envelope;
use crate::store::parse::ParsedMessage;

use clamav::{Clamd, ScanResult};
use rspamd::{Rspamd, RspamdAction};

/// The enhanced status code of a refusal when the step gives no code of its own (ruling 17): `550 5.7.1`.
pub const REJECT_CODE: &str = "5.7.1";

/// The SMTP reply code of a refusal (ruling 17).
pub const REJECT_REPLY: u16 = 550;

/// The reply text of a refusal for a score above `rejectScore`, and of the rspamd action `reject`.
pub const SCORE_REJECT_TEXT: &str = "Message refused by the spam filter";

/// The SMTP reply code of a virus on port 25 (spec 14.1 step 2): `554 5.7.1 Virus found`.
pub const VIRUS_REPLY: u16 = 554;

/// The reply text of a virus on port 25.
pub const VIRUS_TEXT: &str = "Virus found";

/// The reason code of a virus (ruling 18).
pub const VIRUS_REASON: &str = "virus";

/// The reason code of a header block above `MAX_HEADER_BLOCK_BYTES` on the webhook path (Task 11 fix round 1, I2;
/// owner answer Q4): the message is stored as `junk`, not refused.
pub const HEADER_TOO_LARGE_REASON: &str = "header_too_large";

/// The SMTP reply code of a `tempfail` (ruling 17): `451 4.7.1`.
pub const TEMPFAIL_REPLY: u16 = 451;

/// The enhanced status code of a `tempfail` (ruling 17).
pub const TEMPFAIL_CODE: &str = "4.7.1";

/// The reply text of a `tempfail`.
pub const TEMPFAIL_TEXT: &str = "Temporary failure of the message filters, try again later";

/// The code of an empty reason text ([`ReasonCode::new`]).
pub const UNKNOWN_REASON: &str = "unknown";

/// The prefix of the score reason of a DNSBL listing (`dnsbl_<zone>`, ruling N-1).
pub const DNSBL_REASON_PREFIX: &str = "dnsbl_";

/// The prefix of the failure reasons of the `mailproto.filters` step (`registry_error`, `registry_tempfail`; ruling M-c).
pub const REGISTRY_REASON_PREFIX: &str = "registry_";

/// The prefixes of the reason codes that a step of the chain makes (rulings N-1 and M-2): ClamAV, rspamd, a failure
/// of the `mailproto.filters` step, and a DNSBL listing.
pub const STEP_REASON_PREFIXES: [&str; 4] = ["clamav_", "rspamd_", REGISTRY_REASON_PREFIX, DNSBL_REASON_PREFIX];

/// True for a reason code that only a step of the chain gives (rulings M-2 and T10-e): [`VIRUS_REASON`], the DMARC
/// reasons, the codes of the built-in heuristics ([`builtin::SCORES`]), and each code with a prefix of
/// [`STEP_REASON_PREFIXES`]. The result check of `mailproto.filters` ([`crate::registries::check_filter_result`])
/// refuses these codes, so that the row of a message cannot show a step or a heuristic that did not occur.
#[must_use]
pub fn is_reserved_reason(code: &str) -> bool {
    code == VIRUS_REASON
        || code == HEADER_TOO_LARGE_REASON
        || builtin::ACTION_REASONS.contains(&code)
        || is_score_reason(code)
        || STEP_REASON_PREFIXES.iter().any(|prefix| code.starts_with(prefix))
}

/// True for a reserved code of a score reason: a built-in heuristic or a DNSBL listing.
fn is_score_reason(code: &str) -> bool {
    code.starts_with(DNSBL_REASON_PREFIX) || builtin::SCORES.iter().any(|(name, _)| *name == code)
}

/// One reason code of a [`FilterResult`] (Task 9 fix round 2, N-1): 1 to
/// [`MAX_REASON_CHARS`](crate::store::deliver::MAX_REASON_CHARS) bytes of `[a-z0-9_]`, the form that the index row
/// takes (`store::deliver::reasons_text`). [`ReasonCode::new`] is the only way to make one, so a step cannot put a code
/// in the result that makes the store refuse the message.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ReasonCode(String);

impl ReasonCode {
    /// The code of `text`: each ASCII capital in lower case, each other byte outside `[a-z0-9_]` as `_` (so a byte of a
    /// non-ASCII character is one `_`), cut to the first 64 bytes; [`UNKNOWN_REASON`] for an empty text.
    #[must_use]
    pub fn new(text: &str) -> ReasonCode {
        let code: String = text
            .bytes()
            .take(crate::store::deliver::MAX_REASON_CHARS)
            .map(|byte| {
                let byte = byte.to_ascii_lowercase();
                if byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_' { char::from(byte) } else { '_' }
            })
            .collect();
        if code.is_empty() { ReasonCode(UNKNOWN_REASON.to_string()) } else { ReasonCode(code) }
    }

    /// The code as a text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for ReasonCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl PartialEq<str> for ReasonCode {
    fn eq(&self, other: &str) -> bool {
        self.0 == other
    }
}

impl PartialEq<&str> for ReasonCode {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

impl PartialEq<String> for ReasonCode {
    fn eq(&self, other: &String) -> bool {
        &self.0 == other
    }
}

/// How the message came in (ruling 17).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InboundPath {
    /// The SMTP session of port 25: a refusal is an SMTP reply.
    Smtp,
    /// The webhook of the provider (mail-5): the provider accepted the message already, so a refusal is kept as `junk`.
    Webhook,
}

/// What the filters read of one message. It has no `Debug`, so that no log line can show the bytes of the message.
#[derive(Clone, Copy)]
pub struct FilterInput<'a> {
    /// The transaction id (`Transaction::id`; on the webhook path the id of the message): the header `Queue-Id` of
    /// rspamd and the id of each log line of the chain.
    pub id: &'a str,
    /// The envelope of the transaction.
    pub envelope: &'a Envelope,
    /// The bytes of the message (`Prepared::stripped`, ruling 28). A `Bytes`, so the rspamd request sends a cheap clone
    /// and no copy (M4 of the final review).
    pub raw: &'a bytes::Bytes,
    /// The one parse of `raw` (ruling 28).
    pub parsed: &'a ParsedMessage,
    /// The auth results of the message.
    pub auth: &'a AuthResults,
    /// The DNSBL zones that list the client ([`Envelope::dnsbl`]; empty on the webhook path).
    pub dnsbl: &'a DnsblResult,
    /// The domains of the app (`domains` rows), for the heuristic `own_domain_dmarc_fail` (ruling 14).
    pub our_domains: &'a [String],
}

/// The result of the chain, or of the steps so far.
#[derive(Debug, Clone, PartialEq)]
pub struct FilterResult {
    /// The verdict. At the end of the chain, the final verdict: the stronger of [`FilterResult::action`] and the
    /// thresholds of the score ([`apply_thresholds`]). Before that (the result of [`builtin::score_message`] and of
    /// each step), the same as `action`.
    pub verdict: Verdict,
    /// The action verdict: the verdict that a step gave by a rule, not by the score (the DMARC action, `two_domains`;
    /// from Task 9 a virus or a `tempfail`; from Task 10 the verdict of a filter). The score never lowers it.
    pub action: Verdict,
    /// The score. A later step can replace it (rspamd, a registry entry); the thresholds read it at the end.
    pub score: f64,
    /// The reason codes, at most [`builtin::MAX_REASONS`], in the order of the steps.
    pub reasons: Vec<ReasonCode>,
    /// The SMTP reply code of a `reject` ([`REJECT_REPLY`], or [`VIRUS_REPLY`] for a virus on port 25) or of a
    /// `tempfail` ([`TEMPFAIL_REPLY`]); `None` for each other verdict.
    pub smtp_reply: Option<u16>,
    /// The enhanced status code of a `reject` (`5.7.1`) or of a `tempfail` (`4.7.1`); `None` for each other verdict.
    pub smtp_code: Option<String>,
    /// The reply text of a `reject` (for example `DMARC policy of a.test rejects the message`) or of a `tempfail`;
    /// `None` for each other verdict. It holds no address of a user.
    pub smtp_text: Option<String>,
    /// The auth results of the input, with the ARC override of the DMARC action when it applies (ruling 15). The index
    /// row stores these results.
    pub auth: AuthResults,
}

impl FilterResult {
    /// The action `reject` with the code [`REJECT_CODE`] and the reply text `text`.
    fn reject_action(&mut self, text: &str) {
        self.action = Verdict::Reject;
        self.verdict = Verdict::Reject;
        self.smtp_reply = Some(REJECT_REPLY);
        self.smtp_code = Some(REJECT_CODE.to_string());
        self.smtp_text = Some(text.to_string());
    }

    /// The action `tempfail` with `451 4.7.1` ([`TEMPFAIL_TEXT`]), unless the action is stronger already
    /// ([`action_rank`]).
    fn tempfail_action(&mut self) {
        if action_rank(self.action) < action_rank(Verdict::Tempfail) {
            self.action = Verdict::Tempfail;
            self.verdict = Verdict::Tempfail;
            self.smtp_reply = Some(TEMPFAIL_REPLY);
            self.smtp_code = Some(TEMPFAIL_CODE.to_string());
            self.smtp_text = Some(TEMPFAIL_TEXT.to_string());
        }
    }

    /// The action `junk`, unless the action is stronger already.
    fn junk_action(&mut self) {
        if action_rank(self.action) < action_rank(Verdict::Junk) {
            self.action = Verdict::Junk;
            self.verdict = Verdict::Junk;
        }
    }

    /// The action `discard` (the message is accepted and not stored), unless the action is stronger already. It has no
    /// SMTP code: the sender gets the reply of an accepted message.
    fn discard_action(&mut self) {
        if action_rank(self.action) < action_rank(Verdict::Discard) {
            self.action = Verdict::Discard;
            self.verdict = Verdict::Discard;
            self.smtp_reply = None;
            self.smtp_code = None;
            self.smtp_text = None;
        }
    }

    /// A header block above `MAX_HEADER_BLOCK_BYTES` on the webhook path (Task 11 fix round 1, I2): the action goes up
    /// to `junk` (a stronger action, such as `virus`, stays) and the reason [`HEADER_TOO_LARGE_REASON`] is added.
    pub(crate) fn header_too_large(&mut self) {
        self.junk_action();
        self.push_step_reason(HEADER_TOO_LARGE_REASON);
    }

    /// The action `virus` with the reason [`VIRUS_REASON`]. No later step changes it (spec 14.1 item 4).
    fn virus_action(&mut self) {
        self.action = Verdict::Virus;
        self.verdict = Verdict::Virus;
        self.smtp_reply = None;
        self.smtp_code = None;
        self.smtp_text = None;
        self.push_step_reason(VIRUS_REASON);
    }

    /// Adds the reason of a step (Task 9 fix round 1, F-B, F-C). It always has a place: with [`builtin::MAX_REASONS`]
    /// reasons already, the last reason that is not the reason of an action or a step goes (a score reason). So the row
    /// always shows a virus, a DMARC action and what rspamd or a failed step did.
    fn push_step_reason(&mut self, reason: &str) {
        if self.reasons.len() >= builtin::MAX_REASONS
            && let Some(last) = self.reasons.iter().rposition(|kept| !is_step_reason(kept))
        {
            self.reasons.remove(last);
        }
        if self.reasons.len() < builtin::MAX_REASONS {
            self.reasons.push(ReasonCode::new(reason));
        }
    }

    /// True when no later step runs (ruling 16, Task 8 fix round 1, Task 9 ruling I-1): on port 25 a `tempfail`, a
    /// `reject` or a `virus` action. On the webhook path the message is stored (as `junk` or `virus`), so no action
    /// ends the chain there: ClamAV scans the copy of a DMARC `reject`, and the registry sees the copy of an rspamd
    /// `soft reject` or `greylist`. A failure of ClamAV or rspamd with `onError = tempfail` ends the chain on both paths
    /// ([`run_chain`]). A score above `rejectScore` never ends the chain: a later step can replace the score.
    fn ends_chain(&self, path: InboundPath) -> bool {
        match self.action {
            Verdict::Tempfail | Verdict::Reject | Verdict::Virus => path == InboundPath::Smtp,
            _ => false,
        }
    }
}

/// True for the reason of an action or of a step, which [`FilterResult::push_step_reason`] keeps when the list is full:
/// each reserved code ([`is_reserved_reason`]) but a score reason (a heuristic or a DNSBL listing). A score reason can
/// go: up to 16 zones can list a client, and a list that is full of them must still have a place for a virus.
fn is_step_reason(reason: &ReasonCode) -> bool {
    let reason = reason.as_str();
    is_reserved_reason(reason) && !is_score_reason(reason)
}

/// The order of the verdicts that the thresholds can give: `accept` < `junk` < `reject`.
fn rank(verdict: Verdict) -> u8 {
    match verdict {
        Verdict::Accept => 0,
        Verdict::Junk => 1,
        _ => 2,
    }
}

/// The order of the actions of the steps: a step never replaces an action with a weaker one. `accept` < `junk` <
/// `tempfail` < `reject` and `discard` < `virus`.
fn action_rank(verdict: Verdict) -> u8 {
    match verdict {
        Verdict::Accept => 0,
        Verdict::Junk => 1,
        Verdict::Tempfail => 2,
        Verdict::Reject | Verdict::Discard => 3,
        Verdict::Virus => 4,
    }
}

/// The clients of the external steps, made one time from the settings (spec 14.1 steps 2 and 3).
#[derive(Debug)]
pub(crate) struct External {
    /// The clamd client; `None` when `clamav.address` is not set. An address that the settings check let through and
    /// that [`Clamd::parse`] refuses cannot occur; it is a failure of each scan.
    clamd: Option<Result<Clamd, &'static str>>,
    /// The rspamd client; `None` when `rspamd.url` is not set. A client that cannot be made is a failure of each check.
    rspamd: Option<Result<Rspamd, &'static str>>,
}

impl External {
    /// The clients of `settings`.
    pub(crate) fn new(settings: &MailSettings) -> External {
        let clamd = settings
            .clamav_address
            .as_deref()
            .map(|text| Clamd::parse(text).map(|address| Clamd::new(address, settings.clamav_timeout)).ok_or("address"));
        let rspamd = settings.rspamd_url.as_deref().map(|url| Rspamd::new(url, settings.rspamd_timeout, &settings.hostname));
        External { clamd, rspamd }
    }
}

/// The steps after the built-in filter, in the order of spec 14.1.
#[derive(Debug, Clone, Copy)]
enum Step {
    /// ClamAV (Task 9).
    Clamav,
    /// rspamd (Task 9).
    Rspamd,
    /// The `mailproto.filters` registry (Task 10).
    Registry,
}

/// The steps after the built-in filter, in order.
const LATER_STEPS: [Step; 3] = [Step::Clamav, Step::Rspamd, Step::Registry];

/// What a step says about the steps after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Next {
    /// The chain goes on, unless the action ends it ([`FilterResult::ends_chain`]).
    Go,
    /// The step failed with `onError = tempfail`: the chain ends on each path (ruling 16, ruling I-1).
    Stop,
}

impl Step {
    /// The result after this step. The registry is the last step, so it has no [`Next::Stop`].
    async fn run(self, inst: &MailInstance, input: &FilterInput<'_>, current: FilterResult) -> (FilterResult, Next) {
        match self {
            Step::Clamav => clamav_step(inst, input, current).await,
            Step::Rspamd => rspamd_step(inst, input, current).await,
            Step::Registry => (registry::call_filters(inst, input, current).await, Next::Go),
        }
    }
}

/// The ClamAV step (spec 14.1 step 2, ruling 18): a virus is the action `virus`; a failure is `clamav.onError`.
async fn clamav_step(inst: &MailInstance, input: &FilterInput<'_>, mut current: FilterResult) -> (FilterResult, Next) {
    let Some(clamd) = &inst.external.clamd else {
        return (current, Next::Go);
    };
    let scan = match clamd {
        Ok(clamd) => clamd.scan(input.raw).await,
        Err(kind) => ScanResult::Failed(kind),
    };
    let next = match scan {
        ScanResult::Clean => Next::Go,
        ScanResult::Virus => {
            // The name of the virus is not logged (ruling 18).
            tracing::info!(event = "mail_virus_found", id = input.id, "clamd found a virus in a message");
            current.virus_action();
            Next::Go
        }
        ScanResult::Failed(kind) => {
            tracing::warn!(event = "mail_clamav_failed", code = kind, id = input.id, "the clamd scan of a message failed");
            on_error(&mut current, inst.settings.clamav_on_error, "clamav")
        }
    };
    (current, next)
}

/// The rspamd step (spec 14.1 step 3, ruling 19): the score of rspamd replaces the score (the reasons stay), and its
/// action maps to an action of the chain, which never lowers the action before it. Each action but `no action` adds
/// the reason `rspamd_<action>`, also when the action before it stays. A failure is `rspamd.onError`.
async fn rspamd_step(inst: &MailInstance, input: &FilterInput<'_>, mut current: FilterResult) -> (FilterResult, Next) {
    let Some(rspamd) = &inst.external.rspamd else {
        return (current, Next::Go);
    };
    // B-I3 of the final review: the secret store reads the database and decrypts, so the read runs on a blocking
    // thread, not on the async worker. A read at each check keeps a rotation of the secret live. The error of the
    // secret store is not logged: it is not needed to find the cause, and it can name a key.
    let cx = std::sync::Arc::clone(&inst.cx);
    let answer = match rspamd {
        Ok(rspamd) => match ferrobase_spawn::spawn_blocking(move || cx.secret("rspamd.password")).await {
            Ok(Ok(password)) => rspamd.check(input, password.as_deref().map(String::as_str), input.id).await,
            Ok(Err(_)) | Err(_) => Err("secret"),
        },
        Err(kind) => Err(*kind),
    };
    let next = match answer {
        Ok(answer) => {
            current.score = answer.score;
            match answer.action {
                RspamdAction::Reject => {
                    if action_rank(current.action) < action_rank(Verdict::Reject) {
                        current.reject_action(SCORE_REJECT_TEXT);
                    }
                }
                RspamdAction::SoftReject | RspamdAction::Greylist => current.tempfail_action(),
                RspamdAction::AddHeader | RspamdAction::RewriteSubject => current.junk_action(),
                RspamdAction::NoAction => {}
            }
            if let Some(reason) = answer.action.reason() {
                current.push_step_reason(reason);
            }
            Next::Go
        }
        Err(kind) => {
            tracing::warn!(event = "mail_rspamd_failed", code = kind, id = input.id, "the rspamd check of a message failed");
            on_error(&mut current, inst.settings.rspamd_on_error, "rspamd")
        }
    };
    (current, next)
}

/// The result of a failure of the external step `step` (`clamav` or `rspamd`). `accept` adds the reason
/// `<step>_error` and the chain goes on (fix round 1, M-c). `tempfail` adds the reason `<step>_tempfail`, sets the
/// action `tempfail` unless a stronger action stays, and ends the chain on each path (F-B; ruling 16). The reason
/// shows on the row that the step did not check the message.
fn on_error(current: &mut FilterResult, action: FailureAction, step: &str) -> Next {
    match action {
        FailureAction::Accept => {
            current.push_step_reason(&format!("{step}_error"));
            Next::Go
        }
        FailureAction::Tempfail => {
            current.push_step_reason(&format!("{step}_tempfail"));
            current.tempfail_action();
            Next::Stop
        }
    }
}

/// The chain of spec 14.1; each step can end it. The built-in filter runs first. On port 25 its `reject` action ends
/// the chain, so no later step is called (ruling 16); on the webhook path the later steps still run (fix round 1, I2).
/// After the last step the thresholds apply, one time ([`apply_thresholds`]). On the webhook path a `reject` or a
/// `tempfail` becomes `junk` (ruling 17): the provider accepted the message already, and the sender cannot get the
/// reply.
pub async fn run_chain(inst: &MailInstance, input: &FilterInput<'_>, path: InboundPath) -> FilterResult {
    let settings = &inst.settings;
    let mut result = builtin::score_message(input, settings);
    for step in LATER_STEPS {
        if result.ends_chain(path) {
            break;
        }
        inst.note_filter_step();
        let (next, after) = step.run(inst, input, result).await;
        result = next;
        if after == Next::Stop {
            break;
        }
    }
    let result = apply_thresholds(result, settings);
    on_path(result, path)
}

/// The final verdict (spec 14.1, ruling 14, fix round 1 I1): the stronger of the action and the verdict of the score,
/// where a score above `rejectScore` is `reject` and a score above `junkScore` is `junk` (a strict "above"). The score
/// never lowers an action: a `tempfail`, `discard` or `virus` action is the final verdict (ruling 16). A `reject` of the
/// score gets the code [`REJECT_CODE`] and [`SCORE_REJECT_TEXT`]; a `reject` action keeps its own text.
#[must_use]
pub fn apply_thresholds(mut result: FilterResult, settings: &MailSettings) -> FilterResult {
    if matches!(result.action, Verdict::Tempfail | Verdict::Discard | Verdict::Virus) {
        result.verdict = result.action;
        return result;
    }
    let by_score = if result.score > settings.reject_score {
        Verdict::Reject
    } else if result.score > settings.junk_score {
        Verdict::Junk
    } else {
        Verdict::Accept
    };
    result.verdict = if rank(by_score) > rank(result.action) { by_score } else { result.action };
    match (result.verdict, result.action) {
        (Verdict::Reject, Verdict::Reject) => {}
        (Verdict::Reject, _) => {
            result.smtp_reply = Some(REJECT_REPLY);
            result.smtp_code = Some(REJECT_CODE.to_string());
            result.smtp_text = Some(SCORE_REJECT_TEXT.to_string());
        }
        _ => {
            result.smtp_reply = None;
            result.smtp_code = None;
            result.smtp_text = None;
        }
    }
    result
}

/// `result` for the path of the message (ruling 17, spec 14.1 step 2). On port 25 a `virus` is the verdict `reject`
/// with `554 5.7.1 Virus found` (the action stays `virus`). On the webhook path a `reject` or a `tempfail` is `junk`,
/// and a `virus` stays `virus`, each with no SMTP code.
fn on_path(mut result: FilterResult, path: InboundPath) -> FilterResult {
    match (path, result.verdict) {
        (InboundPath::Smtp, Verdict::Virus) => {
            result.verdict = Verdict::Reject;
            result.smtp_reply = Some(VIRUS_REPLY);
            result.smtp_code = Some(REJECT_CODE.to_string());
            result.smtp_text = Some(VIRUS_TEXT.to_string());
        }
        (InboundPath::Webhook, Verdict::Reject | Verdict::Tempfail | Verdict::Virus) => {
            if result.verdict != Verdict::Virus {
                result.verdict = Verdict::Junk;
            }
            result.smtp_reply = None;
            result.smtp_code = None;
            result.smtp_text = None;
        }
        _ => {}
    }
    result
}
