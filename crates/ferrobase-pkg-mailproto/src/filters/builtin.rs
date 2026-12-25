//! The built-in filter (spec 14.1 step 1; plan mail-3 rulings 14, 15, 28): the heuristics with their fixed scores, the
//! DNSBL score and the DMARC action. It does no I/O and applies no threshold (the chain does, at its end).
//!
//! The scores are constants of this file: they need tuning with real mail, and a change is one commit (ruling 14).

use std::net::{Ipv4Addr, Ipv6Addr};

use crate::auth_results::{AuthResult, AuthResults, DmarcCause, DmarcOverride, DmarcPolicy};
use crate::model::Verdict;
use crate::settings::{DmarcAction, DnsblAction, MailSettings};
use crate::store::parse::{ParsedMessage, a_label};

use super::{FilterInput, FilterResult, ReasonCode};

/// The most reason codes of a result (spec 14.1). The later reasons are not kept; their scores count.
pub const MAX_REASONS: usize = 16;

/// The most addresses of `To` and `Cc` together before the heuristic `many_recipients`.
pub const MAX_RECIPIENTS: usize = 50;

/// The attachment name extensions of spec 14.1 that count as executable. An `.iso` counts and is never opened.
pub const EXECUTABLE_EXTENSIONS: &[&str] = &["exe", "scr", "js", "vbs", "bat", "cmd", "com", "pif", "jar", "msi", "lnk", "iso"];

/// No `Date` field, or one that does not parse.
const NO_DATE: (&str, f64) = ("no_date", 1.0);
/// No `Message-ID` field.
const NO_MESSAGE_ID: (&str, f64) = ("no_message_id", 1.0);
/// A `From` of one of our domains that fails DMARC.
const OWN_DOMAIN_DMARC_FAIL: (&str, f64) = ("own_domain_dmarc_fail", 5.0);
/// A display name that holds an address of another domain than the `From` address.
const DISPLAY_NAME_ADDRESS: (&str, f64) = ("display_name_address", 2.0);
/// An attachment whose name has an extension of [`EXECUTABLE_EXTENSIONS`].
const EXECUTABLE_ATTACHMENT: (&str, f64) = ("executable_attachment", 4.0);
/// More than [`MAX_RECIPIENTS`] addresses in `To` and `Cc`.
const MANY_RECIPIENTS: (&str, f64) = ("many_recipients", 2.0);
/// A text body that is only one link to an IP address.
const IP_LINK_ONLY: (&str, f64) = ("ip_link_only", 3.0);

/// The heuristics of ruling 14 and their scores, in the order of their reasons.
pub const SCORES: &[(&str, f64)] =
    &[NO_DATE, NO_MESSAGE_ID, OWN_DOMAIN_DMARC_FAIL, DISPLAY_NAME_ADDRESS, EXECUTABLE_ATTACHMENT, MANY_RECIPIENTS, IP_LINK_ONLY];

/// The reason of the DMARC action of `p=quarantine`.
const DMARC_QUARANTINE: &str = "dmarc_quarantine";
/// The reason of the DMARC action of `p=reject` (also when `dmarcReject = junk`) and of the cause `two_domains`.
const DMARC_REJECT: &str = "dmarc_reject";

/// The reason of the DMARC action of a `temperror` (security C41): `451 4.7.1` on port 25, `junk` on the webhook path.
const DMARC_TEMPERROR: &str = "dmarc_temperror";

/// The reasons of the actions of this filter: a later step keeps them when the list is full.
pub(crate) const ACTION_REASONS: [&str; 3] = [DMARC_QUARANTINE, DMARC_REJECT, DMARC_TEMPERROR];

/// The reply text of the refusal of a message whose `From` fields have more than one domain (ruling 28).
pub const TWO_DOMAINS_TEXT: &str = "Multiple From domains";

/// The longest DNS name that the reply text of a DMARC refusal names.
const MAX_REPLY_DOMAIN: usize = 253;

/// The result of the built-in filter for `input`: the score of the heuristics of ruling 14 and of the DNSBL, and the
/// action verdict of the DMARC action of ruling 15 (with the ARC override). It applies no threshold: the chain applies
/// them one time, after its last step ([`super::apply_thresholds`]; fix round 1, I1). The DMARC action reads the cause
/// of ruling 28: `two_domains` is always a refusal, and `from` and `internal` are a fail with the kept policy. A
/// `temperror` with no cause and with `p=reject`, `p=quarantine` or a policy that is not known is the action `tempfail`
/// with the reason `dmarc_temperror` and one `info` line `mail_dmarc_temperror` (security C41, as changed in mail-3).
/// A `temperror` with `p=none` or no record, and a `permerror` with no cause, have no DMARC action (pre-flight F12).
#[must_use]
pub fn score_message(input: &FilterInput<'_>, settings: &MailSettings) -> FilterResult {
    let parsed = input.parsed;
    let mut result = FilterResult {
        verdict: Verdict::Accept,
        action: Verdict::Accept,
        score: 0.0,
        reasons: Vec::new(),
        smtp_reply: None,
        smtp_code: None,
        smtp_text: None,
        auth: input.auth.clone(),
    };
    let heuristics = [
        (NO_DATE, parsed.date.is_none()),
        (NO_MESSAGE_ID, parsed.message_id.is_none()),
        (OWN_DOMAIN_DMARC_FAIL, from_is_ours(parsed, input.our_domains) && dmarc_failed(input.auth)),
        (DISPLAY_NAME_ADDRESS, display_name_address(parsed)),
        (EXECUTABLE_ATTACHMENT, parsed.file_names.iter().any(|name| is_executable_name(name))),
        (MANY_RECIPIENTS, parsed.to_addresses.len().saturating_add(parsed.cc_addresses.len()) > MAX_RECIPIENTS),
        (IP_LINK_ONLY, is_ip_link_only(&parsed.body_text)),
    ];
    for ((reason, score), trips) in heuristics {
        if trips {
            add(&mut result, reason, score);
        }
    }
    // With `dnsbl.action = reject` the session refused a listed client at RCPT; a listing here (none on the webhook
    // path) is not counted a second time.
    if settings.dnsbl_action == DnsblAction::Score {
        // The code is `dnsbl_` and the zone in the form of `ReasonCode::new`: lower case, `_` for each other byte, at
        // most 64 bytes (Task 9 fix round 2, N-1).
        for zone in &input.dnsbl.listed {
            add(&mut result, &format!("{}{zone}", super::DNSBL_REASON_PREFIX), settings.dnsbl_score);
        }
    }
    match dmarc_action(&mut result.auth, settings) {
        Action::None => {}
        Action::Junk(reason) => {
            add_action_reason(&mut result, reason);
            result.action = Verdict::Junk;
            result.verdict = Verdict::Junk;
        }
        Action::Reject(text) => {
            add_action_reason(&mut result, DMARC_REJECT);
            result.reject_action(&text);
        }
        Action::Tempfail => {
            tracing::info!(
                event = "mail_dmarc_temperror",
                id = input.id,
                policy = result.auth.dmarc.policy.as_str(),
                unknown = result.auth.dmarc.policy_unknown,
                "the DMARC check of the From domain gave temperror"
            );
            add_action_reason(&mut result, DMARC_TEMPERROR);
            result.tempfail_action();
        }
    }
    result
}

/// Adds `score` to the score of `result`, and `reason` (through [`ReasonCode::new`]) to its reasons while it has fewer
/// than [`MAX_REASONS`].
fn add(result: &mut FilterResult, reason: &str, score: f64) {
    result.score += score;
    if result.reasons.len() < MAX_REASONS {
        result.reasons.push(ReasonCode::new(reason));
    }
}

/// Adds the reason of an action. It always has a place (review M1): with [`MAX_REASONS`] reasons already, the last
/// score reason goes, so the index row always shows why the action was taken.
fn add_action_reason(result: &mut FilterResult, reason: &str) {
    result.reasons.truncate(MAX_REASONS.saturating_sub(1));
    result.reasons.push(ReasonCode::new(reason));
}

/// The DMARC action of one message (ruling 15).
enum Action {
    /// No action.
    None,
    /// The verdict `junk`, with the reason.
    Junk(&'static str),
    /// The verdict `reject` with the code `5.7.1`, with the reply text.
    Reject(String),
    /// The verdict `tempfail` (`451 4.7.1`; `junk` on the webhook path), with the reason [`DMARC_TEMPERROR`].
    Tempfail,
}

/// True when the DMARC result counts as a fail: a `fail`, or a result with a cause of ruling 28 (the DMARC check gave no
/// result for the From domain of the index, so the package fails closed).
fn counts_as_fail(auth: &AuthResults) -> bool {
    auth.dmarc.result == AuthResult::Fail || auth.dmarc.cause.is_some()
}

/// True for the heuristic `own_domain_dmarc_fail`: a fail of [`counts_as_fail`], or any `permerror` (pre-flight F12).
fn dmarc_failed(auth: &AuthResults) -> bool {
    counts_as_fail(auth) || auth.dmarc.result == AuthResult::PermError
}

/// The DMARC action (ruling 15, 28). It sets the ARC override in `auth` when the override turns the action off.
fn dmarc_action(auth: &mut AuthResults, settings: &MailSettings) -> Action {
    // From fields of more than one domain cannot escape a `p=reject` of one of them (ruling 28): a refusal with each
    // policy, and no ARC override, because no single domain owner allowed the message.
    if auth.dmarc.cause == Some(DmarcCause::TwoDomains) {
        return Action::Reject(TWO_DOMAINS_TEXT.to_string());
    }
    // A `temperror` of the From domain with a `p=reject` or `p=quarantine` policy, or with a policy that is not known
    // (its DMARC lookups failed), is `451 4.7.1`: the sender controls its own DNS and can make any SPF or DKIM lookup
    // time out, so an accept would bypass the policy (security C41). A trusted ARC pass still clears it.
    let tempfail = auth.dmarc.result == AuthResult::TempError
        && auth.dmarc.cause.is_none()
        && (auth.dmarc.policy != DmarcPolicy::None || auth.dmarc.policy_unknown);
    if tempfail {
        if arc_trusted(auth, &settings.arc_trusted_sealers) {
            auth.dmarc.r#override = Some(DmarcOverride::Arc);
            return Action::None;
        }
        return Action::Tempfail;
    }
    // With `p=none` there is no action, so there is also no override to record (review M4).
    if !counts_as_fail(auth) || auth.dmarc.policy == DmarcPolicy::None {
        return Action::None;
    }
    if arc_trusted(auth, &settings.arc_trusted_sealers) {
        auth.dmarc.r#override = Some(DmarcOverride::Arc);
        return Action::None;
    }
    match (auth.dmarc.policy, settings.dmarc_reject) {
        (DmarcPolicy::None, _) => Action::None,
        (DmarcPolicy::Quarantine, _) => Action::Junk(DMARC_QUARANTINE),
        (DmarcPolicy::Reject, DmarcAction::Junk) => Action::Junk(DMARC_REJECT),
        (DmarcPolicy::Reject, DmarcAction::Reject) => Action::Reject(reject_text(&auth.dmarc.domain)),
    }
}

/// True when ARC passes and its newest sealer is in `trusted` (ASCII case does not count; spec 12.4).
fn arc_trusted(auth: &AuthResults, trusted: &[String]) -> bool {
    auth.arc.result == AuthResult::Pass
        && auth.arc.sealers.first().is_some_and(|newest| trusted.iter().any(|sealer| sealer.eq_ignore_ascii_case(newest)))
}

/// The reply text of a DMARC refusal: `DMARC policy of <domain> rejects the message`. The domain is the From domain of
/// the index, and the sender chose it, so a name that is not a plain DNS name is not written into the reply.
fn reject_text(domain: &str) -> String {
    let plain = !domain.is_empty()
        && domain.len() <= MAX_REPLY_DOMAIN
        && domain.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'));
    if plain {
        format!("DMARC policy of {domain} rejects the message")
    } else {
        "DMARC policy of the From domain rejects the message".to_string()
    }
}

/// True when a domain of the `From` fields is one of `our_domains` (A-label form, ASCII case does not count).
fn from_is_ours(parsed: &ParsedMessage, our_domains: &[String]) -> bool {
    let index = parsed.from_address.rsplit_once('@').map(|(_, domain)| a_label(domain));
    let ours: Vec<String> = our_domains.iter().map(|domain| a_label(domain)).collect();
    index.iter().chain(&parsed.from_domains).any(|domain| !domain.is_empty() && ours.contains(domain))
}

/// True when the display name of the first `From` mailbox holds an address whose domain differs from the domain of the
/// `From` address.
fn display_name_address(parsed: &ParsedMessage) -> bool {
    let Some((_, from_domain)) = parsed.from_address.rsplit_once('@') else {
        return false;
    };
    let from = a_label(from_domain);
    parsed
        .from_name
        .split(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '(' | ')' | '[' | ']' | '"' | '\'' | ',' | ';'))
        .filter_map(|word| word.rsplit_once('@'))
        .any(|(local, domain)| {
            let domain = a_label(domain.trim_end_matches(['.', ':']));
            !local.is_empty() && domain.contains('.') && domain != from
        })
}

/// True when the last extension of an attachment name is in [`EXECUTABLE_EXTENSIONS`]. Dots and white space at the end
/// are not counted (Windows removes them, so `a.exe.` runs as `a.exe`).
fn is_executable_name(name: &str) -> bool {
    let name = name.trim_end_matches(|c: char| c == '.' || c.is_whitespace());
    name.rsplit_once('.').is_some_and(|(_, extension)| EXECUTABLE_EXTENSIONS.iter().any(|known| extension.eq_ignore_ascii_case(known)))
}

/// True when the text, with the white space at its ends removed, is one `http://` or `https://` link whose host is an
/// IPv4 address or an IPv6 literal (ruling 14). A user part before the host (`http://bank.test@192.0.2.7/`) and a port
/// do not change it.
fn is_ip_link_only(text: &str) -> bool {
    let mut words = text.split_whitespace();
    let (Some(link), None) = (words.next(), words.next()) else {
        return false;
    };
    let lower = link.to_ascii_lowercase();
    let Some(rest) = lower.strip_prefix("http://").or_else(|| lower.strip_prefix("https://")) else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    if let Some(literal) = host.strip_prefix('[') {
        return literal.split_once(']').is_some_and(|(address, after)| address.parse::<Ipv6Addr>().is_ok() && is_port(after));
    }
    let (address, port) = host.split_once(':').unwrap_or((host, ""));
    address.parse::<Ipv4Addr>().is_ok() && (port.is_empty() || port.bytes().all(|byte| byte.is_ascii_digit()))
}

/// True for an empty text or a port part (`:` and digits) after an IPv6 literal.
fn is_port(after: &str) -> bool {
    after.is_empty() || after.strip_prefix(':').is_some_and(|port| port.bytes().all(|byte| byte.is_ascii_digit()))
}
