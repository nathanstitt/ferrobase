//! The filter chain of an inbound message (spec 14.1; plan mail-3 rulings 14-17): the built-in filter
//! ([`builtin::score_message`]), then ClamAV, rspamd and the `mailproto.filters` registry. Each step gets the result of
//! the steps before it, and a step can end the chain. The thresholds `junkScore` and `rejectScore` apply after the last
//! step ([`apply_thresholds`]).

pub mod builtin;

use crate::auth_results::AuthResults;
use crate::dnsbl::DnsblResult;
use crate::instance::MailInstance;
use crate::model::Verdict;
use crate::settings::MailSettings;
use crate::smtp::Envelope;
use crate::store::parse::ParsedMessage;

/// The enhanced status code of a refusal when the step gives no code of its own (ruling 17): `550 5.7.1`.
pub const REJECT_CODE: &str = "5.7.1";

/// The reply text of a refusal for a score above `rejectScore`.
pub const SCORE_REJECT_TEXT: &str = "Message refused by the spam filter";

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
    /// The envelope of the transaction.
    pub envelope: &'a Envelope,
    /// The bytes of the message (`Prepared::stripped`, ruling 28).
    pub raw: &'a [u8],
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
    /// The verdict.
    pub verdict: Verdict,
    /// The score.
    pub score: f64,
    /// The reason codes, at most [`builtin::MAX_REASONS`], in the order of the steps.
    pub reasons: Vec<String>,
    /// The enhanced status code of a `reject` (`5.7.1`); `None` for each other verdict.
    pub smtp_code: Option<String>,
    /// The reply text of a `reject` (for example `DMARC policy of a.test rejects the message`); `None` for each other
    /// verdict. It holds no address of a user.
    pub smtp_text: Option<String>,
    /// The auth results of the input, with the ARC override of the DMARC action when it applies (ruling 15). The index
    /// row stores these results.
    pub auth: AuthResults,
}

impl FilterResult {
    /// A `reject` with the code [`REJECT_CODE`] and the reply text `text`.
    fn reject(&mut self, text: &str) {
        self.verdict = Verdict::Reject;
        self.smtp_code = Some(REJECT_CODE.to_string());
        self.smtp_text = Some(text.to_string());
    }

    /// True when no later step runs (ruling 16): a `reject` or a `tempfail`.
    fn ends_chain(&self) -> bool {
        matches!(self.verdict, Verdict::Reject | Verdict::Tempfail)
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

impl Step {
    /// The result after this step. ClamAV and rspamd (Task 9) and the registry (Task 10) are not built in this part of
    /// the plan: each one gives `current` with no change.
    async fn run(self, _inst: &MailInstance, _input: &FilterInput<'_>, current: FilterResult) -> FilterResult {
        match self {
            Step::Clamav | Step::Rspamd | Step::Registry => current,
        }
    }
}

/// The chain of spec 14.1; each step can end it. The built-in filter runs first; its `reject` ends the chain, so no
/// later step is called (ruling 16). After the last step the thresholds apply ([`apply_thresholds`]). On the webhook
/// path a `reject` or a `tempfail` becomes `junk` (ruling 17): the provider accepted the message already, and the
/// sender cannot get the reply.
pub async fn run_chain(inst: &MailInstance, input: &FilterInput<'_>, path: InboundPath) -> FilterResult {
    let settings = &inst.settings;
    let mut result = builtin::score_message(input, settings);
    for step in LATER_STEPS {
        if result.ends_chain() {
            break;
        }
        inst.note_filter_step();
        result = step.run(inst, input, result).await;
    }
    let result = apply_thresholds(result, settings);
    on_path(result, path)
}

/// The thresholds of spec 14.1: a score above `rejectScore` is `reject`, a score above `junkScore` is `junk`. They only
/// raise a verdict: a `junk` stays `junk` with a low score (a DMARC action), and a `reject`, `tempfail`, `discard` or
/// `virus` of a step does not change (ruling 16).
#[must_use]
pub fn apply_thresholds(mut result: FilterResult, settings: &MailSettings) -> FilterResult {
    if !matches!(result.verdict, Verdict::Accept | Verdict::Junk) {
        return result;
    }
    if result.score > settings.reject_score {
        result.reject(SCORE_REJECT_TEXT);
    } else if result.score > settings.junk_score {
        result.verdict = Verdict::Junk;
    }
    result
}

/// `result` for the path of the message: on the webhook path a `reject` or a `tempfail` is `junk`, with no SMTP code
/// (ruling 17).
fn on_path(mut result: FilterResult, path: InboundPath) -> FilterResult {
    if path == InboundPath::Webhook && result.ends_chain() {
        result.verdict = Verdict::Junk;
        result.smtp_code = None;
        result.smtp_text = None;
    }
    result
}
