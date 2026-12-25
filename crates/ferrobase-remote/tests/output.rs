//! The output forms, the exit codes and the ids of the client (spec 2c).

use std::collections::BTreeSet;

use ferrobase_remote::{
    Exit, RemoteError, ids,
    output::{FORMAT, Ndjson, Out, terminal_safe},
};
use serde_json::{Map, Value, json};

use crate::support::{broken_stderr, streams};

/// The JSON value of each line of `text`.
fn lines(text: &str) -> Vec<Value> {
    text.lines().map(|line| serde_json::from_str(line).unwrap_or_else(|error| panic!("not JSON ({error}): {line:?}"))).collect()
}

/// An error with each of the five values.
fn full_error() -> RemoteError {
    let mut error =
        RemoteError::from_answer(409, &json!({"error": {"code": "key_reused", "message": "the key is in use"}}), Some("r1".into()));
    error.hint = Some("send a new key".into());
    error
}

/// O1.
#[test]
fn success_adds_the_format() {
    let (mut io, stdout, stderr) = streams();
    let mut doc = Map::new();
    doc.insert("record".into(), json!({"id": "a"}));
    Out::new(&mut io, true).success(doc).unwrap();
    assert_eq!(lines(&stdout.text()), [json!({"record": {"id": "a"}, "format": FORMAT})]);
    assert_eq!(stderr.text(), "");
}

/// O1, the twin: the text form has no `format` key (ruling 25).
#[test]
fn text_success_has_no_format() {
    let (mut io, stdout, _) = streams();
    let mut doc = Map::new();
    doc.insert("seq".into(), json!(4));
    Out::new(&mut io, false).success(doc).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&stdout.text()).unwrap(), json!({"seq": 4}));
}

/// O2, with `seq` (owner decision D13).
#[test]
fn the_error_document_has_six_keys() {
    let (mut io, stdout, stderr) = streams();
    Out::new(&mut io, true).error(&full_error()).unwrap();
    let docs = lines(&stdout.text());
    assert_eq!(
        docs,
        [json!({"error": {
            "code": "key_reused", "message": "the key is in use", "hint": "send a new key", "status": 409, "requestId": "r1", "seq": null
        }})]
    );
    assert!(stderr.text().contains("the key is in use"), "{}", stderr.text());

    let (mut io, stdout, _) = streams();
    Out::new(&mut io, true).error(&RemoteError::usage("bad")).unwrap();
    let doc = &lines(&stdout.text())[0]["error"];
    let keys: BTreeSet<_> = doc.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys, BTreeSet::from(["code", "message", "hint", "status", "requestId", "seq"]));
    assert_eq!((&doc["hint"], &doc["status"], &doc["requestId"], &doc["seq"]), (&Value::Null, &Value::Null, &Value::Null, &Value::Null));

    // Without --json, stdout holds the result only: an error is text on stderr.
    let (mut io, stdout, stderr) = streams();
    Out::new(&mut io, false).error(&full_error()).unwrap();
    assert_eq!(stdout.text(), "");
    assert!(stderr.text().contains("hint: send a new key"), "{}", stderr.text());
}

/// O2: the document is the contract, so a stderr that refuses the text does not stop it.
#[test]
fn a_broken_stderr_keeps_the_error_document() {
    let (mut io, stdout) = broken_stderr();
    let written = Out::new(&mut io, true).error(&full_error());
    assert!(written.is_ok(), "{written:?}");
    assert_eq!(lines(&stdout.text())[0]["error"]["code"], "key_reused", "{}", stdout.text());

    let (mut io, stdout) = broken_stderr();
    let written = Ndjson::new(&mut io).error(&full_error());
    assert!(written.is_ok(), "{written:?}");
    assert_eq!(lines(&stdout.text())[0]["error"]["code"], "key_reused", "{}", stdout.text());

    // The twin: without --json, stderr is the only output, so its failure is the error of the write.
    let (mut io, _) = broken_stderr();
    assert!(Out::new(&mut io, false).error(&full_error()).is_err());
}

/// O3.
#[test]
fn ndjson_ends_with_end_or_error() {
    let (mut io, stdout, _) = streams();
    let mut stream = Ndjson::new(&mut io);
    stream.record(&json!({"id": "a"})).unwrap();
    stream.out("half").unwrap();
    stream.end(json!({"count": 1})).unwrap();
    assert_eq!(
        lines(&stdout.text()),
        [json!({"record": {"id": "a"}}), json!({"out": "half"}), json!({"end": {"count": 1, "format": FORMAT}})]
    );

    let (mut io, stdout, _) = streams();
    let mut stream = Ndjson::new(&mut io);
    stream.record(&json!({"id": "a"})).unwrap();
    stream.error(&full_error()).unwrap();
    let lines = lines(&stdout.text());
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[1]["error"]["code"], "key_reused");
}

/// O4.
#[test]
fn terminal_safe_escapes_control_characters() {
    for code in (0_u32..0x20).chain(0x7f..0xa0) {
        let character = char::from_u32(code).unwrap();
        let safe = terminal_safe(&format!("a{character}b"));
        if character == '\n' || character == '\t' {
            assert_eq!(safe, format!("a{character}b"));
        } else {
            assert_eq!(safe, format!("a\\u{{{code:x}}}b"), "{code:#x}");
            assert!(!safe.chars().any(char::is_control), "{code:#x}");
        }
    }
    assert_eq!(terminal_safe("plain ünïcode"), "plain ünïcode");
}

/// E1.
#[test]
fn exit_of_status() {
    let cases = [
        (401, Exit::SignIn),
        (403, Exit::NotAllowed),
        (404, Exit::NotFound),
        (400, Exit::Refused),
        (409, Exit::Refused),
        (412, Exit::Refused),
        (413, Exit::Refused),
        (422, Exit::Refused),
        (429, Exit::Unavailable),
        (500, Exit::Unavailable),
        (503, Exit::Unavailable),
        (599, Exit::Unavailable),
        (300, Exit::Failure),
        (405, Exit::Failure),
        (418, Exit::Failure),
        (600, Exit::Failure),
    ];
    for (status, exit) in cases {
        assert_eq!(Exit::of_status(status), exit, "{status}");
    }
    let codes: Vec<u8> = [
        Exit::Success,
        Exit::Failure,
        Exit::Usage,
        Exit::Decision,
        Exit::SignIn,
        Exit::NotAllowed,
        Exit::NotFound,
        Exit::Refused,
        Exit::Unavailable,
        Exit::Unknown,
    ]
    .into_iter()
    .map(Exit::code)
    .collect();
    assert_eq!(codes, (0..=9).collect::<Vec<u8>>());
    assert_eq!(RemoteError::from_answer(502, &json!("not json"), None).code, "invalid_answer");
    assert_eq!(RemoteError::from_answer(502, &json!("not json"), None).exit, Exit::Unavailable);
}

/// True when `text` is 26 characters of Crockford base 32 in upper case, the first `0` to `7`.
fn is_ulid(text: &str) -> bool {
    text.len() == 26
        && text.starts_with(|first: char| ('0'..='7').contains(&first))
        && text.chars().all(|c| "0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(c))
}

/// I1.
#[test]
fn ids_have_the_form() {
    let (first, second) = (ids::new_ulid().unwrap(), ids::new_ulid().unwrap());
    assert!(is_ulid(&first) && is_ulid(&second), "{first} {second}");
    assert_ne!(first, second);
    let (key, other) = (ids::new_write_key().unwrap(), ids::new_write_key().unwrap());
    for key in [&key, &other] {
        assert_eq!(key.len(), 26, "{key}");
        assert!((16..=64).contains(&key.len()) && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'), "{key}");
    }
    assert_ne!(key, other);
}
