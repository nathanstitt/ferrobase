//! The `mailproto.filters` step of the chain (spec 23.1; plan mail-3 rulings 16, 20, 21, M-2, M-c; pre-flight F5):
//! the filters of the apps, after the built-in filter, ClamAV and rspamd. Each entry gets the input of
//! [`filter_input`] (the form `MailprotoFilterInput` of `mailproto-registries.d.ts`). The answers apply in catalogue
//! order. An answer `undefined` or `{}` changes nothing. A `score` replaces the score only when it is higher (ruling
//! T10-d). A `verdict` sets the action only when it is stronger than the action before it, so a filter never lowers
//! the action of a step, and a virus stays a virus (ruling T10-b, security C15). A `reason` is added to the reasons.
//! An entry that fails (a throw, a time-out, no place, an answer that the check of
//! [`crate::registries::check_filter_result`] refuses) follows `filterFailure`.

use ferrobase_js::EntryOutcome;
use serde_json::{Map, Value, json};

use super::{FilterInput, FilterResult, REGISTRY_REASON_PREFIX, action_rank, on_error};
use crate::instance::MailInstance;
use crate::model::Verdict;
use crate::registries::FILTERS;
use crate::settings::FailureAction;

/// The name of this step in its failure reasons (`registry_error`, `registry_tempfail`; ruling M-c).
const STEP: &str = "registry";

/// The most bytes of `headers` in the input of an entry: the sum of the name and value bytes (ruling 20).
pub const MAX_INPUT_HEADER_BYTES: usize = 64 * 1024;

/// The most bytes of `text` in the input of an entry (ruling 20).
pub const MAX_INPUT_TEXT_BYTES: usize = 64 * 1024;

/// The reply text of a `reject` of a filter of an app. It names no app and no rule.
pub const FILTER_REJECT_TEXT: &str = "Message refused by a mail filter";

/// The input of a `mailproto.filters` entry for `input` and the result of the steps before it (spec 23.1, ruling 20).
/// The fields go into `headers` in message order until [`MAX_INPUT_HEADER_BYTES`]; a field that does not fit is left
/// out with all the fields after it. `text` is the first [`MAX_INPUT_TEXT_BYTES`] of the body text, cut at a character
/// boundary. `verdict` is the verdict of the steps before this one, before the thresholds `junkScore` and
/// `rejectScore` apply (a high score alone still shows `accept`); `auth` is the results of the auth checks after the
/// ARC override of DMARC (ruling T10-c).
#[must_use]
pub fn filter_input(input: &FilterInput<'_>, current: &FilterResult) -> Value {
    let envelope = input.envelope;
    let to: Vec<&str> = envelope.rcpts.iter().map(|(address, _)| address.as_str()).collect();
    let reasons: Vec<&str> = current.reasons.iter().map(super::ReasonCode::as_str).collect();
    let parts: Vec<Value> = input
        .parsed
        .parts
        .iter()
        .map(|part| json!({ "type": part.part_type, "name": part.name.as_deref().unwrap_or_default(), "size": part.size }))
        .collect();
    json!({
        "envelope": {
            "from": envelope.mail_from,
            "to": to,
            "clientAddress": envelope.client.to_string(),
            "helo": envelope.helo,
            "tls": envelope.tls.is_some(),
        },
        "headers": headers_of(input.raw),
        "auth": current.auth.to_json(),
        "verdict": current.verdict.as_str(),
        "score": current.score,
        "reasons": reasons,
        "size": input.raw.len(),
        "parts": parts,
        "text": cut_text(&input.parsed.body_text, MAX_INPUT_TEXT_BYTES),
    })
}

/// The result after the entries of `mailproto.filters` (see the module text). The call acts for no user. With no pool
/// (the app has no server code) the step changes nothing. A [`ferrobase_js::RegistryError`] (the catalogue has no
/// `mailproto.filters`, or has it in the other form) follows `filterFailure`, as a failed entry does (pre-flight F5).
pub async fn call_filters(inst: &MailInstance, input: &FilterInput<'_>, mut current: FilterResult) -> FilterResult {
    let Some(pool) = inst.cx.pool() else {
        return current;
    };
    let value = filter_input(input, &current);
    // Withheld: the input holds the headers and the text of the message, and a throw of an entry can copy them into
    // the log line of the pool (security C50).
    let answers = match pool.call_registry_withheld(FILTERS.name, &value, None).await {
        Ok(answers) => answers,
        Err(error) => {
            tracing::error!(event = "mail_filter_failed", code = error.code(), id = input.id, "the filter registry cannot be called");
            failed(&mut current, inst.settings.filter_failure);
            return current;
        }
    };
    for answer in answers {
        match answer.outcome {
            EntryOutcome::Answered(Value::Object(result)) => apply(&mut current, &result),
            // `undefined`: the entry changes nothing.
            EntryOutcome::Answered(_) => {}
            outcome => {
                // The text of the error is not logged: a throw of the app can hold the bytes of the message.
                tracing::error!(
                    event = "mail_filter_failed",
                    package = %answer.package,
                    code = outcome.code().unwrap_or("registry_entry_failed"),
                    id = input.id,
                    "a filter of an app failed"
                );
                failed(&mut current, inst.settings.filter_failure);
            }
        }
    }
    current
}

/// Applies one answer that the result check passed (ruling 21). A verdict sets the action only when it is stronger
/// ([`raises`]): `accept` never changes the action, and no answer changes a virus. A score replaces the score only
/// when it is higher (ruling T10-d), so a filter cannot clear a `junk` or a `reject` that the score alone gives.
fn apply(current: &mut FilterResult, result: &Map<String, Value>) {
    if let Some(score) = result.get("score").and_then(Value::as_f64) {
        current.score = current.score.max(score);
    }
    let code = result.get("smtpCode").and_then(Value::as_str);
    match result.get("verdict").and_then(Value::as_str).and_then(Verdict::parse) {
        Some(Verdict::Junk) if raises(current, Verdict::Junk) => current.junk_action(),
        Some(Verdict::Reject) if raises(current, Verdict::Reject) => {
            current.reject_action(FILTER_REJECT_TEXT);
            set_code(current, code);
        }
        Some(Verdict::Tempfail) if raises(current, Verdict::Tempfail) => {
            current.tempfail_action();
            set_code(current, code);
        }
        Some(Verdict::Discard) if raises(current, Verdict::Discard) => current.discard_action(),
        _ => {}
    }
    if let Some(reason) = result.get("reason").and_then(Value::as_str) {
        current.push_step_reason(reason);
    }
}

/// True when `verdict` is a stronger action than the action of `current` (ruling 16): a filter never lowers the action
/// of a step, so a virus stays a virus (spec 14.1 item 4, security C15).
fn raises(current: &FilterResult, verdict: Verdict) -> bool {
    action_rank(verdict) > action_rank(current.action)
}

/// The `smtpCode` of the answer, when it has one, in place of the default code of the action.
fn set_code(current: &mut FilterResult, code: Option<&str>) {
    if let Some(code) = code {
        current.smtp_code = Some(code.to_string());
    }
}

/// The result of a failed entry or call: `filterFailure` with the reason `registry_error` or `registry_tempfail`
/// (ruling M-c). Each failed entry gives the same reason, so the row shows it one time.
fn failed(current: &mut FilterResult, action: FailureAction) {
    let seen = current.reasons.iter().any(|kept| kept.as_str().starts_with(REGISTRY_REASON_PREFIX));
    if !seen {
        // The registry is the last step, so the `Next` of a failure ends nothing.
        on_error(current, action, STEP);
    } else if action == FailureAction::Tempfail {
        current.tempfail_action();
    }
}

/// The `headers` of the input: each field of the top header block of `raw` by its lower-case name, each value the list
/// of the field values of that name in message order, until [`MAX_INPUT_HEADER_BYTES`].
fn headers_of(raw: &[u8]) -> Map<String, Value> {
    let mut headers = Map::new();
    let mut used = 0_usize;
    for (name, value) in crate::store::trace::header_fields(raw) {
        let name = String::from_utf8_lossy(name).trim().to_ascii_lowercase();
        let value = unfold(value);
        let size = name.len().saturating_add(value.len());
        if used.saturating_add(size) > MAX_INPUT_HEADER_BYTES {
            break;
        }
        used = used.saturating_add(size);
        if let Some(Value::Array(values)) = headers.get_mut(&name) {
            values.push(Value::String(value));
        } else {
            headers.insert(name, Value::Array(vec![Value::String(value)]));
        }
    }
    headers
}

/// The text of a field value: each line end removed (a fold keeps its white space), with no white space at the ends.
fn unfold(value: &[u8]) -> String {
    let text: String = String::from_utf8_lossy(value).chars().filter(|c| *c != '\r' && *c != '\n').collect();
    text.trim().to_string()
}

/// The first `max` bytes of `text`, cut at a character boundary.
fn cut_text(text: &str, max: usize) -> &str {
    let mut end = max.min(text.len());
    while !text.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    text.get(..end).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::{MAX_INPUT_HEADER_BYTES, cut_text, headers_of};

    /// The text is cut at a character boundary: 5 bytes of two-byte characters are 2 characters.
    #[test]
    fn the_text_is_cut_at_a_character() {
        let text = "\u{e9}".repeat(10);
        assert_eq!(cut_text(&text, 5), "\u{e9}".repeat(2));
        assert_eq!(cut_text(&text, 4), "\u{e9}".repeat(2));
        assert_eq!(cut_text(&text, 100), text, "a short text stays");
        assert_eq!(cut_text("abc", 0), "");
    }

    /// The headers are by lower-case name, in message order, unfolded; a field that does not fit is left out with each
    /// field after it, also a field that would fit.
    #[test]
    fn the_headers_are_in_order_and_capped() {
        let raw = b"Subject: one\r\nX-A: first\r\n second\r\nx-a: third\r\n\r\nbody\r\n";
        let headers = headers_of(raw);
        assert_eq!(headers.get("subject"), Some(&serde_json::json!(["one"])));
        assert_eq!(headers.get("x-a"), Some(&serde_json::json!(["first second", "third"])));
        let keys: std::collections::BTreeSet<&str> = headers.keys().map(String::as_str).collect();
        assert_eq!(keys, std::collections::BTreeSet::from(["subject", "x-a"]));

        let big = "b".repeat(MAX_INPUT_HEADER_BYTES);
        let raw = format!("X-First: a\r\nX-Big: {big}\r\nX-Last: c\r\n\r\nbody\r\n");
        let headers = headers_of(raw.as_bytes());
        let keys: std::collections::BTreeSet<&str> = headers.keys().map(String::as_str).collect();
        assert_eq!(keys, std::collections::BTreeSet::from(["x-first"]), "x-last fits but comes after the field that does not");
    }
}
