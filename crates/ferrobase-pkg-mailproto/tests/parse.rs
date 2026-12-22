//! The parse of a message into its index and part list (plan mail-2, Task 5; spec 9.4, 10.1, 10.2, 10.4).
//!
//! Every input is hostile mail: no panic, every range inside the input, every limit kept. The messages are the files of
//! `tests/fixtures/` (see `SOURCES.md`) and a few small texts that a test builds. P6 (random part sizes) and P10b (random
//! header blocks) print their seed (set `MAILPROTO_PARSE_SEED` to run one seed again).
use std::borrow::Cow;
use std::path::PathBuf;

use ferrobase_pkg_mailproto::store::parse::{
    CalendarPart, MAX_DEPTH, MAX_HEADER_BLOCK_BYTES, ParseLimits, ParsedMessage, parse_message, thread_key,
};
use ferrobase_pkg_mailproto::store::trace::strip_own_auth_results;
use mail_parser::{MessageParser, Source};

/// Each fixture file.
const FIXTURES: [&str; 16] = [
    "plain.eml",
    "alternative.eml",
    "related.eml",
    "attachments.eml",
    "forwarded.eml",
    "forwarded-b64.eml",
    "calendar.eml",
    "charsets.eml",
    "broken-boundary.eml",
    "no-headers.eml",
    "many-parts.eml",
    "nested.eml",
    "nested-100.eml",
    "own-ar.eml",
    "dkim-signed.eml",
    "smime-signed.eml",
];

/// The limits of production (`maxIndexedParts` 256, `maxMessageBytes` 25 MiB) and 1 MiB of body text.
const LIMITS: ParseLimits = ParseLimits { max_parts: 256, max_text_bytes: 1 << 20, max_message_bytes: 26_214_400 };

fn fixture(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name);
    std::fs::read(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

fn parse(name: &str) -> ParsedMessage {
    parse_message(&fixture(name), &LIMITS)
}

fn ids(parsed: &ParsedMessage) -> Vec<&str> {
    parsed.parts.iter().map(|part| part.id.as_str()).collect()
}

fn range(raw: &[u8], at: [u64; 2]) -> &[u8] {
    let start = usize::try_from(at[0]).expect("an offset");
    let end = start.checked_add(usize::try_from(at[1]).expect("a length")).expect("no overflow");
    raw.get(start..end).unwrap_or_else(|| panic!("the range {at:?} is outside the input of {} bytes", raw.len()))
}

/// Each range of `parsed` lies inside `raw`, and each header block ends where its body starts.
fn assert_ranges_inside(name: &str, raw: &[u8], parsed: &ParsedMessage) {
    assert!(!parsed.parts.is_empty(), "{name}: the part list is empty");
    for part in &parsed.parts {
        range(raw, part.header);
        range(raw, part.body);
        assert_eq!(part.header[0] + part.header[1], part.body[0], "{name} {}: the header ends where the body starts", part.id);
    }
}

/// P1: the headers are decoded and each field keeps its cap (spec 9.4).
#[test]
fn headers_are_decoded() {
    let parsed = parse("plain.eml");
    assert!(parsed.parse_ok);
    assert_eq!(parsed.message_id.as_deref(), Some("plain-1@example.test"));
    assert_eq!(parsed.in_reply_to.as_deref(), Some("r25@example.test"));
    assert_eq!(parsed.subject, "Re: Café meeting");
    assert_eq!(parsed.thread_key, "café meeting");
    assert_eq!(parsed.from_name, "Ann Example");
    assert_eq!(parsed.from_address, "ann@example.test");
    assert_eq!(parsed.reply_to, "replies@example.test");
    assert_eq!(parsed.to_text, "Bob Example <bob@example.test>, carol@example.test");
    assert_eq!(parsed.cc_text, "\"Dan, the Reviewer\" <Dan@example.test>");
    assert_eq!(parsed.to_addresses, ["bob@example.test", "carol@example.test"]);
    assert_eq!(parsed.cc_addresses, ["dan@example.test"]);
    assert_eq!(parsed.date, Some(1_797_330_600_000), "2026-12-15T10:30:00Z in ms");
    assert_eq!(parsed.received_count, 2);
    let expected: Vec<String> = (6..=25).map(|n| format!("r{n:02}@example.test")).collect();
    assert_eq!(parsed.references, expected, "the last 20 of 25");

    // A subject of 1,200 characters of two bytes each is cut to 1,000 characters at a character boundary.
    let long = "é".repeat(1_200);
    let parsed = parse_message(format!("Subject: {long}\r\n\r\nbody\r\n").as_bytes(), &LIMITS);
    assert_eq!(parsed.subject.chars().count(), 1_000);
    assert_eq!(parsed.subject, "é".repeat(1_000));
    // The twin: a subject at the cap is kept whole.
    let parsed = parse_message(format!("Subject: {}\r\n\r\nbody\r\n", "é".repeat(1_000)).as_bytes(), &LIMITS);
    assert_eq!(parsed.subject, "é".repeat(1_000));

    // The ids are cut to 998 bytes, at a character boundary.
    let id = format!("{}@example.test", "ü".repeat(600));
    let raw = format!("Message-ID: <{id}>\r\nIn-Reply-To: <{id}>\r\nReferences: <{id}>\r\n\r\nbody\r\n");
    let parsed = parse_message(raw.as_bytes(), &LIMITS);
    let message_id = parsed.message_id.expect("a message id");
    assert!(message_id.len() <= 998 && message_id.len() >= 996, "{} bytes", message_id.len());
    assert!(id.starts_with(&message_id));
    assert!(parsed.in_reply_to.expect("an in-reply-to").len() <= 998);
    assert!(parsed.references.iter().all(|reference| reference.len() <= 998), "{:?}", parsed.references);

    // `to_text` and `cc_text` are cut to 4,000 characters; the address lists keep each address.
    let many: Vec<String> = (0..400).map(|n| format!("Person {n} <p{n}@example.test>")).collect();
    let raw = format!("To: {list}\r\nCc: {list}\r\n\r\nbody\r\n", list = many.join(", "));
    let parsed = parse_message(raw.as_bytes(), &LIMITS);
    assert_eq!(parsed.to_text.chars().count(), 4_000);
    assert_eq!(parsed.cc_text.chars().count(), 4_000);
    assert_eq!(parsed.to_addresses.len(), 400);
    assert_eq!(parsed.to_addresses.last().map(String::as_str), Some("p399@example.test"));

    // A header block above `MAX_HEADER_BLOCK_BYTES`: the fields after the limit are not read, and the body range stays.
    let filler = |bytes: usize| format!("X-Filler: {}\r\n", "f".repeat(100)).repeat(bytes / 112 + 1);
    let over = format!("{}Subject: late\r\n\r\nbody\r\n", filler(MAX_HEADER_BLOCK_BYTES + 1_000));
    let parsed = parse_message(over.as_bytes(), &LIMITS);
    assert_eq!(parsed.subject, "", "the subject is after the limit");
    assert_eq!(range(over.as_bytes(), parsed.parts[0].body), b"body\r\n");
    // The twin: below the limit the subject is read.
    let under = format!("{}Subject: late\r\n\r\nbody\r\n", filler(MAX_HEADER_BLOCK_BYTES - 1_000));
    assert_eq!(parse_message(under.as_bytes(), &LIMITS).subject, "late");
}

/// P2 (B6): each range gives its part. The reference is `mail-parser` itself, with transfer-encoded messages left as
/// leaves (as the package parses them).
#[test]
fn each_range_gives_its_part() {
    let wide = ParseLimits { max_parts: 1_000, ..LIMITS };
    for name in FIXTURES {
        let raw = fixture(name);
        for limits in [LIMITS, wide] {
            assert_ranges_inside(name, &raw, &parse_message(&raw, &limits));
        }
        let parsed = parse_message(&raw, &wide);
        let Some(reference) = MessageParser::new().max_encoded_nesting(0).max_depth(MAX_DEPTH).parse(&raw) else {
            assert!(!parsed.parse_ok, "{name}: the parser gives nothing");
            assert_eq!(parsed.parts.len(), 1, "{name}: one part covers the input");
            continue;
        };
        let leaves: Vec<_> = reference.parts().filter(|part| !part.is_multipart()).collect();
        assert_eq!(parsed.parts.len(), leaves.len(), "{name}: one entry for each leaf and each message part");
        for (entry, part) in parsed.parts.iter().zip(&leaves) {
            assert_eq!(part.message().source(), Source::Raw, "{name} {}", entry.id);
            assert_eq!(range(&raw, entry.body), part.raw_body(), "{name} {}: the encoded body", entry.id);
            assert_eq!(range(&raw, entry.header), part.raw_headers(), "{name} {}: the header block", entry.id);
        }
    }

    assert_eq!(ids(&parse("plain.eml")), ["1"]);
    assert_eq!(ids(&parse("alternative.eml")), ["1", "2"]);
    assert_eq!(ids(&parse("attachments.eml")), ["1", "2", "3", "4"]);
    assert_eq!(ids(&parse("smime-signed.eml")), ["1", "2"]);
    // RFC 3501, section 6.4.5: the body of a message part is `<id>.1` when it is not a multipart, and its parts are
    // `<id>.1`, `<id>.2` when it is.
    let forwarded = parse("forwarded.eml");
    assert_eq!(ids(&forwarded), ["1", "1.1", "2", "2.1", "2.2"]);
    let types: Vec<&str> = forwarded.parts.iter().map(|part| part.part_type.as_str()).collect();
    assert_eq!(types, ["message/rfc822", "text/plain", "message/rfc822", "text/plain", "application/pdf"]);
    let raw = fixture("forwarded.eml");
    assert!(range(&raw, forwarded.parts[0].body).starts_with(b"From: First Sender"), "part 1 is the whole message");
    assert_eq!(range(&raw, forwarded.parts[1].body), b"The body of the first message.", "part 1.1 is its body");

    // B6: in mail-parser 1.0.6 the parts of a transfer-encoded message part have offsets in the decoded bytes
    // (`Source::Decoded`), not in the raw input. The package does not open such a part: it is one leaf entry whose
    // range is its encoded body in the raw input.
    let raw = fixture("forwarded-b64.eml");
    let decoded = MessageParser::new().parse(&raw).expect("a message");
    let inner = decoded.messages().nth(1).expect("mail-parser opens the encoded message by default");
    assert!(matches!(inner.source(), Source::Decoded(_)), "the inner offsets are in the decoded bytes");
    let parsed = parse_message(&raw, &LIMITS);
    assert_eq!(ids(&parsed), ["1", "2"]);
    assert_eq!(parsed.parts[1].part_type, "message/rfc822");
    assert_eq!(parsed.parts[1].encoding.as_deref(), Some("base64"));
    assert!(range(&raw, parsed.parts[1].body).starts_with(b"RnJvbTog"), "the encoded body of the raw input");
}

/// P3: the main body, the snippet, the HTML part and the other parts (rulings 19, 20).
#[test]
fn body_text_and_snippet() {
    let parsed = parse("alternative.eml");
    assert_eq!(parsed.body_text.trim_end(), "The plain text of the plan. It has a soft line break.");
    assert_eq!(parsed.snippet, "The plain text of the plan. It has a soft line break.");
    assert_eq!(parsed.html_part.as_deref(), Some("2"));
    assert!(parsed.other_parts.is_empty(), "{:?}", parsed.other_parts);

    // HTML only: the text of the HTML, with the tags, the style, the script and the comments gone.
    let parsed = parse("related.eml");
    assert_eq!(parsed.html_part.as_deref(), Some("1"));
    assert_eq!(parsed.snippet, "Look at the logo & the text: Bye");
    for gone in ["<", ">", "color", "var x", "hidden", "&amp;", "&nbsp;"] {
        assert!(!parsed.body_text.contains(gone), "{gone:?} in {:?}", parsed.body_text);
    }

    // The snippet has at most 200 characters, with white space folded.
    let body = "word \t\r\n  ".repeat(300);
    let parsed = parse_message(format!("Subject: s\r\n\r\n{body}").as_bytes(), &LIMITS);
    assert_eq!(parsed.snippet.chars().count(), 200);
    assert!(!parsed.snippet.contains("  ") && !parsed.snippet.contains(['\t', '\r', '\n']), "{:?}", parsed.snippet);
    // `body_text` keeps its cap of bytes, at a character boundary.
    let small = ParseLimits { max_text_bytes: 101, ..LIMITS };
    let parsed = parse_message(format!("Subject: s\r\n\r\n{}", "é".repeat(100)).as_bytes(), &small);
    assert_eq!(parsed.body_text, "é".repeat(50));

    let parsed = parse("attachments.eml");
    assert_eq!(parsed.body_text.trim_end(), "The three files are attached.");
    assert_eq!(parsed.other_parts, ["2", "3", "4"], "the PDF, the DOCX and the EXE");
    assert_eq!(parsed.html_part, None);
    assert!(!parsed.body_text.contains("JVBER"), "no attachment body in the body text");
}

/// P4: attachments (ruling 16) and the calendar part.
#[test]
fn attachments_and_calendar() {
    assert!(parse("attachments.eml").has_attachments);
    assert!(!parse("related.eml").has_attachments, "an inline image with a cid and no name");
    assert!(!parse("plain.eml").has_attachments);
    let parsed = parse("attachments.eml");
    let names: Vec<Option<&str>> = parsed.parts.iter().map(|part| part.name.as_deref()).collect();
    assert_eq!(names, [None, Some("report.pdf"), Some("notes.docx"), Some("setup.exe")]);
    assert_eq!(parsed.parts[1].disposition.as_deref(), Some("attachment"));
    assert_eq!(parsed.parts[1].size, 36, "base64: three quarters of the encoded length less the line ends (ruling 17)");
    assert_eq!(parse("related.eml").parts[1].cid.as_deref(), Some("logo@example.test"));

    let parsed = parse("calendar.eml");
    let Some(CalendarPart { method, ical }) = parsed.calendar else { panic!("no calendar part") };
    assert_eq!(method, "REQUEST");
    assert!(ical.starts_with("BEGIN:VCALENDAR"), "{ical}");
    assert!(ical.contains("UID:planning-1@example.test"), "{ical}");
    assert_eq!(parse("plain.eml").calendar, None);
}

/// P5: a broken message is kept with what parses (spec 10.4, ruling 5 of the spec).
#[test]
fn broken_input_is_kept() {
    for name in ["no-headers.eml", "broken-boundary.eml"] {
        let raw = fixture(name);
        let parsed = parse_message(&raw, &LIMITS);
        assert_eq!(parsed.parse_ok, MessageParser::new().parse(&raw).is_some(), "{name}: as the parser says");
        assert_ranges_inside(name, &raw, &parsed);
        let end = parsed.parts.iter().map(|part| part.body[0] + part.body[1]).max();
        assert_eq!(end, Some(raw.len() as u64), "{name}: a part covers the body to its end");
    }
    let parsed = parse("no-headers.eml");
    assert!(!parsed.parse_ok);
    assert_eq!(parsed.parts[0].part_type, "application/octet-stream");
    assert!(parse("broken-boundary.eml").parse_ok);

    let parsed = parse_message(b"", &LIMITS);
    assert_eq!(parsed.parts.len(), 1);
    assert_eq!((parsed.parts[0].header, parsed.parts[0].body), ([0, 0], [0, 0]));

    // A `Content-Length` claim changes no range: the parser does not read it.
    let base = "From: ann@example.test\r\nSubject: small\r\n\r\nhello\r\n";
    let claim = format!("Content-Length: 2000000000\r\n{base}");
    let plain = parse_message(base.as_bytes(), &LIMITS);
    let claimed = parse_message(claim.as_bytes(), &LIMITS);
    assert_ranges_inside("claim", claim.as_bytes(), &claimed);
    assert_eq!(claimed.parts.len(), plain.parts.len());
    let shift = u64::try_from(claim.len() - base.len()).expect("a length");
    assert_eq!(claimed.parts[0].body, [plain.parts[0].body[0] + shift, plain.parts[0].body[1]]);
    assert_eq!(range(claim.as_bytes(), claimed.parts[0].body), b"hello\r\n");

    // A message above `max_message_bytes` is not parsed: one part covers it. The twin at the limit is parsed.
    let raw = fixture("plain.eml");
    let size = raw.len() as u64;
    let over = parse_message(&raw, &ParseLimits { max_message_bytes: size - 1, ..LIMITS });
    assert!(!over.parse_ok);
    assert_eq!(over.subject, "");
    assert_eq!(over.parts.len(), 1);
    assert_eq!((over.parts[0].header, over.parts[0].body), ([0, 0], [0, size]));
    let at = parse_message(&raw, &ParseLimits { max_message_bytes: size, ..LIMITS });
    assert!(at.parse_ok);
    assert_eq!(at.subject, "Re: Café meeting");
}

/// The next number of a xorshift64* generator.
fn next(state: &mut u64) -> u64 {
    *state ^= *state >> 12;
    *state ^= *state << 25;
    *state ^= *state >> 27;
    state.wrapping_mul(0x2545_f491_4f6c_dd1d)
}

/// The seed of a random test, printed: `MAILPROTO_PARSE_SEED`, else the clock.
fn seed(test: &str) -> u64 {
    let seed = std::env::var("MAILPROTO_PARSE_SEED").ok().and_then(|seed| seed.parse().ok()).unwrap_or_else(|| {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        u64::try_from(now.as_nanos() & u128::from(u64::MAX)).unwrap_or(1) | 1
    });
    println!("{test}: seed {seed}");
    seed
}

/// P6: the part list stops at `max_parts`, and the parser stops there too (`MessageParser::max_parts`).
#[test]
fn parts_stop_at_the_limit() {
    let raw = fixture("many-parts.eml");
    let parsed = parse_message(&raw, &LIMITS);
    assert_eq!(parsed.parts.len(), 256);
    assert_eq!(range(&raw, parsed.parts[254].body), b"p255");
    // The parser stopped in the last entry: it holds the bytes that were not parsed, to the end.
    let last = parsed.parts.last().expect("a last part");
    assert_eq!(last.part_type, "application/octet-stream");
    let rest = range(&raw, last.body);
    assert!(rest.starts_with(b"p256") && rest.windows(4).any(|window| window == b"p300"), "the rest: {} bytes", rest.len());
    // The twin: with room for all, each part is its own entry.
    let wide = parse_message(&raw, &ParseLimits { max_parts: 1_000, ..LIMITS });
    assert_eq!(wide.parts.len(), 300);
    assert_eq!(range(&raw, wide.parts[255].body), b"p256");

    let seed = seed("parts_stop_at_the_limit");
    let mut state = seed;
    let mut raw = b"Subject: many\r\nContent-Type: multipart/mixed; boundary=\"b\"\r\n\r\n".to_vec();
    for n in 0..10_000 {
        let size = usize::try_from(next(&mut state) % 200).unwrap_or(0);
        raw.extend_from_slice(format!("--b\r\nContent-Type: text/plain\r\n\r\n{n}:").as_bytes());
        raw.extend(std::iter::repeat_n(b'x', size));
        raw.extend_from_slice(b"\r\n");
    }
    raw.extend_from_slice(b"--b--\r\n");
    for max_parts in [1, 2, 256] {
        let parsed = parse_message(&raw, &ParseLimits { max_parts, ..LIMITS });
        assert_eq!(parsed.parts.len(), max_parts, "seed {seed}");
        assert_ranges_inside("generated", &raw, &parsed);
    }
}

/// P7: deep nesting is bounded, with no stack overflow on a thread of 2 MiB.
#[test]
fn deep_nesting_is_bounded() {
    let worker = ferrobase_spawn::thread("parse-nesting").stack_size(2 * 1024 * 1024);
    let handle = worker
        .spawn(|| {
            let parsed = parse("nested.eml");
            let deepest = parsed.parts.last().expect("a part").id.clone();
            assert_eq!(parsed.parts.len(), 51, "50 message parts and the innermost body");
            assert_eq!(deepest, ["1"; 51].join("."));
            assert_eq!(range(&fixture("nested.eml"), parsed.parts[50].body), b"The innermost body.\n");

            let raw = fixture("nested-100.eml");
            let parsed = parse_message(&raw, &LIMITS);
            // Each level is one message part, and its message is one container: the walk stops at MAX_DEPTH entries.
            assert_eq!(MAX_DEPTH, 60, "the limit of the plan, not the parser's default of 64");
            assert_eq!(parsed.parts.len(), MAX_DEPTH, "one entry for each container that the parser opened");
            let deepest = parsed.parts.last().expect("a part").id.split('.').count();
            assert_eq!(deepest, MAX_DEPTH, "the id of the last entry has one level for each container");
            assert_ranges_inside("nested-100.eml", &raw, &parsed);
        })
        .expect("a thread");
    if let Err(panic) = handle.join() {
        std::panic::resume_unwind(panic);
    }
}

/// P8: charsets. A charset that does not exist is read as UTF-8 with replacement characters.
#[test]
fn charsets() {
    let parsed = parse("charsets.eml");
    assert_eq!(parsed.subject, "Café crème", "ISO-8859-1");
    assert_eq!(parsed.from_name, "日本語", "Shift_JIS");
    assert_eq!(parsed.body_text.trim_end(), "Bad charset text: \u{fffd}\u{fffd} ok");
    assert_eq!(parsed.other_parts, ["2", "3"]);
    let charsets: Vec<Option<&str>> = parsed.parts.iter().map(|part| part.charset.as_deref()).collect();
    assert_eq!(charsets, [Some("x-no-such-charset"), Some("iso-8859-1"), Some("shift_jis")]);
}

/// P9: the thread key (ruling 15).
#[test]
fn thread_keys() {
    assert_eq!(thread_key("Re: Re[2]: Fwd: AW: [team] Hello  World"), "hello world");
    assert_eq!(thread_key("SV: Antw: WG: x"), "x");
    assert_eq!(thread_key("Fw:"), "", "an empty key: no fall back to the subject");
    assert_eq!(thread_key("RE:re:  Lunch\t plans "), "lunch plans");
    assert_eq!(thread_key("fwd:[list] [other] Note"), "note");
    // The twins: a word that is not a prefix stays, and a subject without a prefix is only folded.
    assert_eq!(thread_key("Report: Q4"), "report: q4");
    assert_eq!(thread_key("Hello  World"), "hello world");
    assert_eq!(thread_key("Re"), "re");
}

/// P10: our `Authentication-Results` headers are removed before the store (spec 10.1, RFC 8601 section 5).
#[test]
fn our_auth_results_are_removed() {
    let raw = fixture("own-ar.eml");
    let stripped = strip_own_auth_results(&raw, "mx.example.test");
    assert!(matches!(stripped, Cow::Owned(_)));
    let text = String::from_utf8(raw.clone()).expect("ASCII");
    let expected = text
        .replace("Authentication-Results: mx.example.test; spf=pass smtp.mailfrom=example.test\n", "")
        .replace("authentication-results:\n\t(a comment) MX.Example.Test 1;\n\tdkim=fail header.d=example.test\n", "");
    assert_ne!(expected, text);
    assert_eq!(String::from_utf8_lossy(&stripped), expected, "only our two headers go; the body line stays");

    // The twin: the results of another host stay, and only that host's go when it is the id.
    let other = strip_own_auth_results(&raw, "other.test");
    let expected = text.replace("Authentication-Results: other.test; dkim=pass header.d=example.test\n", "");
    assert_eq!(String::from_utf8_lossy(&other), expected);

    // An id that only starts with ours is another id.
    let longer = b"Authentication-Results: mx.example.test.evil; spf=pass\r\nSubject: s\r\n\r\nbody\r\n";
    assert!(matches!(strip_own_auth_results(longer, "mx.example.test"), Cow::Borrowed(_)));
    // CRLF line ends, a quoted id, and the last header of the block.
    let crlf = b"Subject: s\r\nAuthentication-Results: \"mx.example.test\"; none\r\n\r\nbody\r\n";
    assert_eq!(strip_own_auth_results(crlf, "mx.example.test").as_ref(), b"Subject: s\r\n\r\nbody\r\n");
    // Lines end at LF only, as in mail-parser: a CR is white space. Each case also holds for mail-parser (P10b).
    let strip = |raw: &'static [u8]| strip_own_auth_results(raw, "mx.example.test");
    let c2: &[u8] =
        b"X: a\rAuthentication-Results: mx.example.test; x\r\n\nAuthentication-Results: mx.example.test; dkim=pass\r\n\r\nbody\r\n";
    assert_eq!(String::from_utf8_lossy(&strip(c2)), String::from_utf8_lossy(c2), "C2: the second header is in the body");
    assert!(matches!(strip(c2), Cow::Borrowed(_)));
    let c1 = b"Subject: s\r\r\nAuthentication-Results: mx.example.test; dkim=pass\r\n\r\nbody\r\n";
    assert_eq!(String::from_utf8_lossy(&strip(c1)), "Subject: s\r\r\n\r\nbody\r\n", "C1: CR CR LF ends one line, not the block");
    let bare_cr: &[u8] = b"Subject: s\rAuthentication-Results: mx.example.test; spf=pass\r\n\r\nbody\r\n";
    assert!(matches!(strip(bare_cr), Cow::Borrowed(_)), "after a bare CR it is the subject, not a field");
    let cr_space: &[u8] = b"Subject: s\r Authentication-Results: mx.example.test; x\r\n\r\nbody\r\n";
    assert!(matches!(strip(cr_space), Cow::Borrowed(_)), "after CR SP it is the subject, not a field");
    let line_cr_space = b"Subject: s\r\n\r Authentication-Results: mx.example.test; x\r\n\r\nbody\r\n";
    assert_eq!(strip(line_cr_space).as_ref(), b"Subject: s\r\n\r\nbody\r\n", "a line that starts with CR SP has a field");
    // The id is read as RFC 8601 and RFC 2045 say: a quoted string loses its quoted pairs, and a token ends at a
    // tspecial, a control or a byte that is not ASCII. One trailing dot and the case do not count.
    let ids: [&[u8]; 6] = [
        b"\"mx.example\\.test\"; dkim=pass",
        b"mx.example.test,x; dkim=pass",
        b"mx.example.test/x",
        b"MX.Example.Test.; dkim=pass",
        b"mx.example.test\xff; dkim=pass",
        b"(a (nested) \\) comment) mx.example.test; dkim=pass",
    ];
    for id in ids {
        let raw = [b"Authentication-Results: ".as_slice(), id, b"\r\n\r\nb"].concat();
        assert_eq!(String::from_utf8_lossy(&strip_own_auth_results(&raw, "mx.example.test")), "\r\nb", "{}", String::from_utf8_lossy(id));
    }
    // The twins: another id stays.
    for id in [b"mx.example.testx; dkim=pass".as_slice(), b"\"mx.example.test x\"; dkim=pass", b"mx.example.test..; x"] {
        let raw = [b"Authentication-Results: ".as_slice(), id, b"\r\n\r\nb"].concat();
        assert!(matches!(strip_own_auth_results(&raw, "mx.example.test"), Cow::Borrowed(_)), "{}", String::from_utf8_lossy(id));
    }
    // A message of only our header gives an empty blob: the parse of it is one empty part, not a panic.
    let only = strip(b"Authentication-Results: mx.example.test; spf=pass");
    assert!(only.is_empty());
    let parsed = parse_message(&only, &LIMITS);
    assert!(!parsed.parse_ok);
    assert_eq!(parsed.parts.len(), 1);
    assert_eq!((parsed.parts[0].header, parsed.parts[0].body), ([0, 0], [0, 0]));
    // Input with none of our headers is not copied.
    let plain = fixture("plain.eml");
    assert!(matches!(strip_own_auth_results(&plain, "mx.example.test"), Cow::Borrowed(_)));
    assert!(matches!(strip_own_auth_results(b"", "mx.example.test"), Cow::Borrowed(_)));
}

/// Whether a results value names `ours` as its `authserv-id`, read by the test's own reader of RFC 8601 section 2.2 and
/// RFC 2045 section 5.1: white space and nested comments (with quoted pairs) first, then a quoted string (its quoted
/// pairs undone, read to the end when it has no closing quote) or a token (ASCII graphic bytes that are not tspecials).
/// The compare folds ASCII case and drops one trailing dot.
fn names_ours(value: &[u8], ours: &[u8]) -> bool {
    const TSPECIALS: &[u8] = b"()<>@,;:\\\"/[]?=";
    let mut index = 0;
    let mut comments = 0u32;
    let mut id = Vec::new();
    // The states: 0 white space and comments, 1 a quoted string, 2 a token.
    let mut state = 0;
    while index < value.len() {
        let byte = value[index];
        index += 1;
        match state {
            0 if comments > 0 => match byte {
                b'\\' => index += 1,
                b'(' => comments += 1,
                b')' => comments -= 1,
                _ => {}
            },
            0 => match byte {
                b' ' | b'\t' | b'\r' | b'\n' => {}
                b'(' => comments = 1,
                b'"' => state = 1,
                _ if byte.is_ascii_graphic() && !TSPECIALS.contains(&byte) => {
                    id.push(byte);
                    state = 2;
                }
                _ => return false,
            },
            1 => match byte {
                b'"' => break,
                b'\\' => {
                    if let Some(next) = value.get(index) {
                        id.push(*next);
                    }
                    index += 1;
                }
                _ => id.push(byte),
            },
            _ if byte.is_ascii_graphic() && !TSPECIALS.contains(&byte) => id.push(byte),
            _ => break,
        }
    }
    if state == 0 {
        return false;
    }
    let id = id.strip_suffix(b".").unwrap_or(&id);
    let ours = ours.strip_suffix(b".").unwrap_or(ours);
    id.eq_ignore_ascii_case(ours)
}

/// One header that mail-parser shows: the name in lower case, and the raw value.
type ShownHeader = (String, Vec<u8>);

/// The top headers that mail-parser shows, and the body; `None` when it gives no message.
fn shown(raw: &[u8]) -> Option<(Vec<ShownHeader>, Vec<u8>)> {
    let message = MessageParser::new().parse(raw)?;
    let root = message.root();
    let headers = root.headers().iter().map(|header| (header.raw_name().to_ascii_lowercase(), header.raw_value().to_vec())).collect();
    Some((headers, root.root_part().raw_body().to_vec()))
}

/// P10b: random header blocks of fields, bare CR, LF, CRLF, folds, and results headers of our id and of another id.
/// After the strip, mail-parser shows no results header of our id, and it shows every other header and the body as it
/// did before.
#[test]
fn our_auth_results_go_for_mail_parser_too() {
    const OURS: &str = "mx.example.test";
    const PIECES: [&[u8]; 31] = [
        b"\0",
        b"\xc3\xa9",
        b"\xff",
        b" X-B: b",
        b"\tAuthentication-Results: mx.example.test; x",
        b":Authentication-Results: mx.example.test; x",
        b"Authentication-Results: (c (d) \\) e) mx.example.test; x",
        b"Authentication-Results: \"mx.example\\.test\"; x",
        b"Authentication-Results: \"other\\\".test\"; x",
        b"Authentication-Results: mx.example.test,x; y",
        b"Authentication-Results: mx.example.test/x",
        b"Authentication-Results: MX.example.test.; x",
        b"Authentication-Results: mx.example.test\xff; x",
        b"Authentication-Results: \"mx.example.test",
        b"no colon here",
        b"\x0c",
        b":",
        b"Subject: s",
        b"X-A: a",
        b"Received: from relay",
        b"Authentication-Results: mx.example.test; spf=pass",
        b"authentication-results :MX.Example.Test; dkim=pass",
        b"Authentication-Results:\r\n mx.example.test; dmarc=pass",
        b"Authentication-Results: other.test; dkim=pass",
        b"\r",
        b"\n",
        b"\r\n",
        b"\r\n ",
        b"\n\t",
        b" ",
        b"\r ",
    ];
    let seed = seed("our_auth_results_go_for_mail_parser_too");
    let mut state = seed;
    let mut stripped_cases = 0;
    for case in 0..20_000 {
        let mut raw = Vec::new();
        let pieces = 1 + next(&mut state) % 12;
        for _ in 0..pieces {
            let pick = usize::try_from(next(&mut state)).unwrap_or(0) % PIECES.len();
            raw.extend_from_slice(PIECES[pick]);
        }
        raw.extend_from_slice(b"\r\n\r\nbody\r\nAuthentication-Results: mx.example.test; in the body\r\n");
        let out = strip_own_auth_results(&raw, OURS);
        let Some((before, body_before)) = shown(&raw) else {
            continue;
        };
        let (after, body_after) = shown(&out).unwrap_or_else(|| panic!("seed {seed} case {case}: no message after the strip"));
        let ours = |(name, value): &(String, Vec<u8>)| name == "authentication-results" && names_ours(value, OURS.as_bytes());
        let context = || format!("seed {seed} case {case}: {:?} -> {:?}", String::from_utf8_lossy(&raw), String::from_utf8_lossy(&out));
        assert!(!after.iter().any(ours), "our header is still shown; {}", context());
        let others: Vec<_> = before.iter().filter(|header| !ours(header)).collect();
        assert_eq!(others, after.iter().collect::<Vec<_>>(), "the other headers; {}", context());
        assert_eq!(body_before, body_after, "the body; {}", context());
        if before.iter().any(ours) {
            stripped_cases += 1;
        }
    }
    assert!(stripped_cases > 1_000, "{stripped_cases} cases had our header");
}
