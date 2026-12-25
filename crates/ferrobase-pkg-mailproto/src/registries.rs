//! The four function registries of the package (spec 23, plan ruling 27) and the check of the result of each. Each check
//! is a pure function of the value, and each fault gives the path of the key at fault. An entry that returns `undefined`
//! gives `null`, which changes nothing in each registry.

use std::time::Duration;

use ferrobase_js::{Cardinality, RegistryDecl, RegistryForm, ValueFault};
use serde_json::{Map, Value};

/// The most characters of the `reason` of a filter result (spec 23.1).
const MAX_FILTER_REASON: usize = 64;

/// The most characters of the `reason` of a refused send: the length of the `detail` of a delivery (spec 9.1).
const MAX_REFUSE_REASON: usize = 500;

/// `mailproto.filters` (spec 23.1): the end of the filter chain. A failed entry gives `pkg.mailproto.filterFailure`.
pub const FILTERS: RegistryDecl = RegistryDecl {
    name: "mailproto.filters",
    form: RegistryForm::Function,
    cardinality: Cardinality::Many,
    check: check_filter_result,
    limit: Duration::from_secs(5),
    max_entries: 16,
    failure: "the message gets pkg.mailproto.filterFailure (accept or tempfail) and an error line mail_filter_failed",
};

/// `mailproto.delivered` (spec 23.2): after the commit of an inbound copy. The result is ignored.
pub const DELIVERED: RegistryDecl = RegistryDecl {
    name: "mailproto.delivered",
    form: RegistryForm::Function,
    cardinality: Cardinality::Many,
    check: check_delivered_result,
    limit: Duration::from_secs(5),
    max_entries: 16,
    failure: "the copy stays delivered; the failure is logged",
};

/// `mailproto.beforeSend` (spec 23.3): the send gate, before the queue. It fails closed.
pub const BEFORE_SEND: RegistryDecl = RegistryDecl {
    name: "mailproto.beforeSend",
    form: RegistryForm::Function,
    cardinality: Cardinality::Many,
    check: check_before_send_result,
    limit: Duration::from_secs(2),
    max_entries: 16,
    failure: "the send is refused with mail_send_unavailable",
};

/// `mailproto.extract` (spec 23.4, plan rulings 25 and 26): the text of a part type that no built-in extractor reads. The
/// limit is 10 s, the most that the core allows.
pub const EXTRACT: RegistryDecl = RegistryDecl {
    name: "mailproto.extract",
    form: RegistryForm::Function,
    cardinality: Cardinality::Many,
    check: check_extract_result,
    limit: Duration::from_secs(10),
    max_entries: 16,
    failure: "the part gets no text from the registry, and the built-in extractor runs",
};

/// The result of a filter: `null`, or `{ verdict?, score?, reason?, smtpCode? }` (spec 23.1).
///
/// # Errors
/// The fault, with the path of the key.
pub fn check_filter_result(value: &Value) -> Result<(), ValueFault> {
    let Some(object) = object_or_null(value)? else { return Ok(()) };
    only_keys(object, &["verdict", "score", "reason", "smtpCode"])?;
    if let Some(verdict) = object.get("verdict") {
        let allowed = ["accept", "junk", "reject", "discard", "tempfail"];
        if !verdict.as_str().is_some_and(|text| allowed.contains(&text)) {
            return Err(ValueFault::new("$.verdict", "is not accept, junk, reject, discard or tempfail"));
        }
    }
    if let Some(score) = object.get("score")
        && !score.as_f64().is_some_and(f64::is_finite)
    {
        return Err(ValueFault::new("$.score", "is not a finite number"));
    }
    if let Some(reason) = object.get("reason") {
        let Some(text) = reason.as_str().filter(|text| {
            (1..=MAX_FILTER_REASON).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        }) else {
            return Err(ValueFault::new("$.reason", "is not 1 to 64 characters of [a-z0-9_]"));
        };
        // Plan mail-3, ruling M-2: the row of a message must not show a step that did not occur.
        if crate::filters::is_reserved_reason(text) {
            return Err(ValueFault::new("$.reason", "is a reason code of a step of the filter chain"));
        }
    }
    if let Some(code) = object.get("smtpCode") {
        let Some(code) = code.as_str().filter(|code| enhanced_code(code)) else {
            return Err(ValueFault::new("$.smtpCode", "is not an enhanced status code of class 4 or 5 (5.7.1)"));
        };
        // Plan mail-3, ruling 21: the code is the reply of a refusal, so its class is the class of the verdict.
        let class = match object.get("verdict").and_then(Value::as_str) {
            Some("reject") => "5.",
            Some("tempfail") => "4.",
            _ => return Err(ValueFault::new("$.smtpCode", "needs the verdict reject or tempfail")),
        };
        if !code.starts_with(class) {
            return Err(ValueFault::new("$.smtpCode", "has another class than the verdict (5 for reject, 4 for tempfail)"));
        }
    }
    Ok(())
}

/// The result of `mailproto.delivered`: any value (it is ignored).
///
/// # Errors
/// None.
pub fn check_delivered_result(_value: &Value) -> Result<(), ValueFault> {
    Ok(())
}

/// The result of `mailproto.beforeSend`: `null`, `{}` or `{ refuse: { reason } }` (spec 23.3).
///
/// # Errors
/// The fault, with the path of the key.
pub fn check_before_send_result(value: &Value) -> Result<(), ValueFault> {
    let Some(object) = object_or_null(value)? else { return Ok(()) };
    only_keys(object, &["refuse"])?;
    let Some(refuse) = object.get("refuse") else { return Ok(()) };
    let Some(refuse) = refuse.as_object() else { return Err(ValueFault::new("$.refuse", "is not an object")) };
    only_keys_at(refuse, &["reason"], "$.refuse")?;
    let ok = refuse
        .get("reason")
        .and_then(Value::as_str)
        .is_some_and(|text| (1..=MAX_REFUSE_REASON).contains(&text.chars().count()) && !text.chars().any(char::is_control));
    if !ok {
        return Err(ValueFault::new("$.refuse.reason", "is not 1 to 500 characters with no control character"));
    }
    Ok(())
}

/// The result of `mailproto.extract`: `null` (the entry does not read the type) or `{ text }` (spec 23.4, plan ruling 25).
///
/// # Errors
/// The fault, with the path of the key.
pub fn check_extract_result(value: &Value) -> Result<(), ValueFault> {
    let Some(object) = object_or_null(value)? else { return Ok(()) };
    only_keys(object, &["text"])?;
    match object.get("text") {
        Some(Value::String(_)) => Ok(()),
        Some(_) => Err(ValueFault::new("$.text", "is not a text")),
        None => Err(ValueFault::new("$.text", "is missing")),
    }
}

/// `None` for `null`, the object for an object, else a fault.
fn object_or_null(value: &Value) -> Result<Option<&Map<String, Value>>, ValueFault> {
    match value {
        Value::Null => Ok(None),
        Value::Object(object) => Ok(Some(object)),
        _ => Err(ValueFault::new("$", "is not an object or undefined")),
    }
}

fn only_keys(object: &Map<String, Value>, keys: &[&str]) -> Result<(), ValueFault> {
    only_keys_at(object, keys, "$")
}

fn only_keys_at(object: &Map<String, Value>, keys: &[&str], path: &str) -> Result<(), ValueFault> {
    match object.keys().find(|key| !keys.contains(&key.as_str())) {
        Some(unknown) => Err(ValueFault::new(format!("{path}.{unknown}"), "is not a key of this object")),
        None => Ok(()),
    }
}

/// True for `<class>.<subject>.<detail>` of RFC 3463 with the class 4 or 5, and 1 to 3 digits in each other part.
fn enhanced_code(text: &str) -> bool {
    let mut parts = text.split('.');
    let class = parts.next();
    let digits = |part: Option<&str>| part.is_some_and(|part| (1..=3).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_digit()));
    matches!(class, Some("4" | "5")) && digits(parts.next()) && digits(parts.next()) && parts.next().is_none()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::check_filter_result;

    /// G1 (plan mail-3, ruling 21, rulings M-2 and F6; security C18): each bad form of a filter result is a
    /// `ValueFault` at its key, and each good form passes.
    #[test]
    fn the_result_check() {
        let bad = [
            (json!({ "verdict": "virus" }), "$.verdict"),
            (json!({ "score": "NaN" }), "$.score"),
            (json!({ "reason": "Bad-Reason" }), "$.reason"),
            (json!({ "reason": "" }), "$.reason"),
            (json!({ "reason": "a".repeat(65) }), "$.reason"),
            (json!({ "verdict": "reject", "smtpCode": "4.7.1" }), "$.smtpCode"),
            (json!({ "verdict": "tempfail", "smtpCode": "5.7.1" }), "$.smtpCode"),
            (json!({ "smtpCode": "5.7.1" }), "$.smtpCode"),
            (json!({ "verdict": "junk", "smtpCode": "5.7.1" }), "$.smtpCode"),
            (json!({ "verdict": "accept", "smtpCode": "5.7.1" }), "$.smtpCode"),
            (json!({ "verdict": "reject", "smtpCode": "5.7" }), "$.smtpCode"),
            (json!({ "reason": "virus" }), "$.reason"),
            (json!({ "reason": "dmarc_reject" }), "$.reason"),
            (json!({ "reason": "dmarc_quarantine" }), "$.reason"),
            (json!({ "reason": "dmarc_temperror" }), "$.reason"),
            (json!({ "reason": "clamav_error" }), "$.reason"),
            (json!({ "reason": "rspamd_reject" }), "$.reason"),
            (json!({ "reason": "registry_tempfail" }), "$.reason"),
            (json!({ "reason": "dnsbl_zen_test" }), "$.reason"),
            // Ruling T10-e: the codes of the built-in heuristics are reserved too.
            (json!({ "reason": "no_date" }), "$.reason"),
            (json!({ "reason": "executable_attachment" }), "$.reason"),
        ];
        for (value, path) in bad {
            assert_eq!(check_filter_result(&value).map_err(|fault| fault.path), Err(path.to_string()), "{value}");
        }
        for good in [
            json!(null),
            json!({}),
            json!({ "verdict": "reject", "score": 3.5, "reason": "app_rule", "smtpCode": "5.7.1" }),
            json!({ "verdict": "tempfail", "smtpCode": "4.7.0" }),
            json!({ "verdict": "junk", "score": 9, "reason": "app_rule" }),
            json!({ "verdict": "discard" }),
            json!({ "reason": "a".repeat(64) }),
            json!({ "reason": "a" }),
            // Only the exact code `virus` and the prefixes at the start are reserved.
            json!({ "reason": "app_virus" }),
            json!({ "reason": "my_clamav_rule" }),
            json!({ "reason": "app_no_date" }),
        ] {
            assert!(check_filter_result(&good).is_ok(), "{good}");
        }
    }
}
