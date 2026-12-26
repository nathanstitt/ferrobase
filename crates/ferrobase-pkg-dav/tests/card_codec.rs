//! The vCard codec (plan dav-4, Task 3, V1, V3-V6, V14; spec 9.3, 15, 16.2, 16.3; rulings 3-7, R-C2, R-C6): the index of
//! a card, the built card, the conversion between 3.0 and 4.0, the merge of a web edit and the structure check. The seed
//! cards are the files of `example/packages/contacts/seed-assets/`; each other input and each expected text is a file in
//! `tests/fixtures/vcard/`.
use std::path::{Path, PathBuf};

use axum::http::{HeaderMap, HeaderValue, header};
use calcard::vcard::{VCard, VCardVersion};
use calcard::{Entry, Parser};
use ferrobase_pkg_dav::DavError;
use ferrobase_pkg_dav::carddav::address_data::AddressDataRequest;
use ferrobase_pkg_dav::carddav::codec::VCardCodec;
use ferrobase_pkg_dav::carddav::convert::{asked_version, convert};
use ferrobase_pkg_dav::carddav::home::MAX_MEMBERS;
use ferrobase_pkg_dav::carddav::index::{checked_members, index_of};
use ferrobase_pkg_dav::carddav::scan::scan;
use ferrobase_pkg_dav::object::{CodecCtx, IndexValues, ObjectCodec};
use serde_json::{Map, Value, json};

/// 2026-01-01T00:00:00Z: the `objects.modified` value of the builds that have one.
const JAN_1: i64 = 1_767_225_600_000;

/// The seed cards of the example package `contacts`.
const SEED: [&str; 7] = ["card-pref", "apple-card", "zoe", "team", "shared-card", "bob-card", "bob-group"];

/// The index keys of a card (spec 9.3).
const KEYS: [&str; 10] = ["uid", "fullName", "givenName", "familyName", "email", "phone", "org", "title", "note", "kind"];

/// A text with CRLF line ends, as RFC 6350 writes them (the files have LF).
fn crlf(path: &Path) -> String {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    text.replace("\r\n", "\n").replace('\n', "\r\n")
}

fn fixture_path(dir: &str, name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/vcard").join(dir).join(name)
}

/// The fixture `name` of `dir`, with CRLF.
fn fixture(dir: &str, name: &str) -> String {
    crlf(&fixture_path(dir, name))
}

/// The seed card `name` (no extension), with CRLF, as the seed stores it.
fn seed(name: &str) -> String {
    crlf(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example/packages/contacts/seed-assets").join(format!("{name}.vcf")))
}

/// The JSON of a fixture.
fn json_of(dir: &str, name: &str) -> Value {
    serde_json::from_str(&fixture(dir, name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// The parsed card of `text`.
fn card(text: &str) -> VCard {
    match Parser::new(text).entry() {
        Entry::VCard(card) => card,
        other => panic!("not a vCard: {other:?}"),
    }
}

/// The index values of a JSON object, by the spec's keys.
fn values_of(value: &Value) -> IndexValues {
    let object = value.as_object().unwrap_or_else(|| panic!("not an object: {value}"));
    IndexValues(KEYS.iter().filter_map(|key| object.get(*key).map(|value| (*key, value.clone()))).collect())
}

/// The JSON object of index values.
fn json_values(values: &IndexValues) -> Value {
    Value::Object(values.0.iter().map(|(key, value)| ((*key).to_string(), value.clone())).collect::<Map<String, Value>>())
}

fn version_text(version: VCardVersion) -> &'static str {
    match version {
        VCardVersion::V3_0 => "3.0",
        VCardVersion::V4_0 => "4.0",
        VCardVersion::V2_0 => "2.0",
        VCardVersion::V2_1 => "2.1",
    }
}

fn ctx(modified: Option<i64>) -> CodecCtx {
    CodecCtx {
        calendar_tz: None,
        max_series_instances: 0,
        modified,
        components: Vec::new(),
        subject: ("contacts".to_string(), "01ROWID".to_string()),
    }
}

/// The codec of an entry with the versions `versions` (the first is the build version).
fn codec(versions: &[VCardVersion]) -> VCardCodec {
    VCardCodec { versions: versions.to_vec() }
}

fn both() -> VCardCodec {
    codec(&[VCardVersion::V4_0, VCardVersion::V3_0])
}

/// The unfolded content lines of a text.
fn lines(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.split("\r\n").filter(|line| !line.is_empty()) {
        match (line.strip_prefix(' ').or_else(|| line.strip_prefix('\t')), out.last_mut()) {
            (Some(rest), Some(last)) => last.push_str(rest),
            _ => out.push(line.to_string()),
        }
    }
    out
}

/// The status, the precondition and the code of a refusal.
fn refusal(error: &DavError) -> (u16, &'static str, &'static str) {
    match error {
        DavError::Status { status, precondition, code } => (*status, precondition.as_ref().map_or("", |p| p.local), code),
        other => panic!("not a status: {other:?}"),
    }
}

/// V1 (ruling 3; the seed of Task 1): the index of each seed card and of a card with no `pref` email is the expected
/// JSON, and `check` gives the same values and the UID.
#[test]
fn the_index_of_each_card() {
    let mut inputs: Vec<(String, String)> = SEED.iter().map(|name| ((*name).to_string(), seed(name))).collect();
    inputs.push(("no-pref".to_string(), fixture("index", "no-pref.vcf")));
    assert!(!inputs.is_empty());
    let mut wrong = Vec::new();
    for (name, text) in &inputs {
        let expected = json_of("index", &format!("{name}.json"));
        let index = index_of(&card(text)).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        let have = json!({ "version": version_text(index.version), "values": json_values(&index.values) });
        if have != expected {
            wrong.push(format!("{name}: {have} != {expected}"));
        }
        let (_, values, uid) = both().check(text, &ctx(None)).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert_eq!(values, index.values, "{name}: check gives the index");
        assert_eq!(Some(uid.as_str()), expected["values"]["uid"].as_str(), "{name}");
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Ruling 3: the note is cut to 4,000 characters at a character boundary.
#[test]
fn a_long_note_is_cut() {
    let text = fixture("index", "no-pref.vcf").replace("NOTE:Line one", &format!("NOTE:{}", "é".repeat(4_010)));
    let index = index_of(&card(&text)).unwrap_or_else(|e| panic!("{e:?}"));
    let note = index.values.0.get("note").and_then(Value::as_str).unwrap_or_default();
    assert_eq!(note.chars().count(), 4_000, "{}", note.len());
    assert!(note.chars().all(|c| c == 'é'));
}

/// V3 (spec 15; Review Focus 1): a 4.0 `KIND:group` and a 3.0 `X-ADDRESSBOOKSERVER-KIND:group` both give `kind: group`;
/// the twin: a card with no kind is `individual`.
#[test]
fn groups_in_both_versions() {
    for (name, kind) in [("team", "group"), ("bob-group", "group"), ("apple-card", "individual"), ("card-pref", "individual")] {
        let index = index_of(&card(&seed(name))).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert_eq!(index.values.0.get("kind"), Some(&json!(kind)), "{name}");
    }
}

/// V4 (ruling 7): a built card has the fixed bytes of its fixture, in 4.0 and in 3.0; two builds give the same bytes,
/// and the build of the first fixture passes the check with the same index.
#[test]
fn a_built_card_is_fixed() {
    for (name, modified) in [("b01-person", Some(JAN_1)), ("b02-group", None)] {
        let values = values_of(&json_of("build", &format!("{name}.json")));
        for (version, codec) in [("4.0", both()), ("3.0", codec(&[VCardVersion::V3_0, VCardVersion::V4_0]))] {
            let built = codec.build(&values, &ctx(modified));
            assert_eq!(built, fixture("build", &format!("{name}-{version}.vcf")), "{name} {version}");
            assert_eq!(codec.build(&values, &ctx(modified)), built, "{name} {version}: the same bytes");
        }
    }
    let values = values_of(&json_of("build", "b01-person.json"));
    let built = both().build(&values, &ctx(Some(JAN_1)));
    let (_, again, uid) = both().check(&built, &ctx(None)).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!((again, uid.as_str()), (values, "web-1@example.test"));
}

/// The text of the email line whose value is `value` (any case) in `text`.
fn line_of<'a>(text: &'a [String], value: &str) -> &'a str {
    text.iter().find(|line| line.to_ascii_lowercase().ends_with(&format!(":{}", value.to_ascii_lowercase()))).map_or("", |line| line)
}

/// V5 (B1, R-C6; Review Focus 1): an Apple 3.0 group converted to 4.0 has `KIND:group` and its `MEMBER` lines, and back
/// to 3.0 the `X-ADDRESSBOOKSERVER-` lines again. `PREF=1` becomes `TYPE=pref` and back. The index of each converted
/// card is the index of its source. A conversion to the stored version gives the stored bytes.
#[test]
fn conversion_keeps_groups() {
    let raw = seed("bob-group");
    let member = "urn:uuid:1b2c3d4e-5f6a-4b7c-8d9e-0f1a2b3c4d66";
    let four = convert(&raw, &card(&raw), VCardVersion::V4_0);
    let four_lines = lines(&four);
    assert!(four_lines.contains(&"VERSION:4.0".to_string()), "{four_lines:?}");
    assert!(four_lines.contains(&"KIND:group".to_string()), "{four_lines:?}");
    assert!(four_lines.contains(&format!("MEMBER:{member}")), "{four_lines:?}");
    assert!(!four.contains("X-ADDRESSBOOKSERVER"), "{four_lines:?}");
    let three = convert(&four, &card(&four), VCardVersion::V3_0);
    let three_lines = lines(&three);
    assert!(three_lines.contains(&"VERSION:3.0".to_string()), "{three_lines:?}");
    assert!(three_lines.contains(&"X-ADDRESSBOOKSERVER-KIND:group".to_string()), "{three_lines:?}");
    assert!(three_lines.contains(&format!("X-ADDRESSBOOKSERVER-MEMBER:{member}")), "{three_lines:?}");
    assert!(!three_lines.iter().any(|line| line.starts_with("KIND") || line.starts_with("MEMBER")), "{three_lines:?}");
    for text in [&four, &three] {
        let converted = index_of(&card(text)).unwrap_or_else(|e| panic!("{e:?}")).values;
        assert_eq!(converted, index_of(&card(&raw)).unwrap_or_else(|e| panic!("{e:?}")).values, "{text}");
    }

    let pref = seed("card-pref");
    let three = convert(&pref, &card(&pref), VCardVersion::V3_0);
    let line = line_of(&lines(&three), "petra@example.test").to_ascii_lowercase();
    assert!(line.contains("pref") && !line.contains("pref=1"), "{line}");
    assert_eq!(index_of(&card(&three)).map(|index| index.values).ok(), index_of(&card(&pref)).map(|index| index.values).ok());
    let apple = seed("apple-card");
    let four = convert(&apple, &card(&apple), VCardVersion::V4_0);
    let line = line_of(&lines(&four), "johnny@example.test").to_ascii_uppercase();
    assert!(line.contains("PREF=1") && !line.contains("TYPE=PREF") && !line.contains(",PREF"), "{line}");
    assert_eq!(index_of(&card(&four)).map(|index| index.values).ok(), index_of(&card(&apple)).map(|index| index.values).ok());

    assert_eq!(convert(&raw, &card(&raw), VCardVersion::V3_0), raw, "the stored version: the stored bytes");
}

/// Ruling 5: the version that a GET asks for, from `Accept` or from `address-data` (which wins).
#[test]
fn the_asked_version() {
    let with = |accept: &str| {
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT, HeaderValue::from_str(accept).unwrap_or_else(|e| panic!("{e}")));
        headers
    };
    assert_eq!(asked_version(&with("text/vcard; version=3.0"), None), Some(VCardVersion::V3_0));
    assert_eq!(asked_version(&with("text/html, Text/VCard;version=\"4.0\""), None), Some(VCardVersion::V4_0));
    assert_eq!(asked_version(&with("text/vcard"), None), None);
    assert_eq!(asked_version(&with("text/plain; version=3.0"), None), None);
    assert_eq!(asked_version(&with("text/vcard; version=5.0"), None), None);
    assert_eq!(asked_version(&HeaderMap::new(), None), None);
    let request = AddressDataRequest { props: None, version: Some(VCardVersion::V4_0) };
    assert_eq!(asked_version(&with("text/vcard; version=3.0"), Some(&request)), Some(VCardVersion::V4_0));
}

/// The merge of `current` (the index of `raw` with `changes`) into `raw`.
fn merged(raw: &str, changes: &[(&'static str, Value)]) -> String {
    let codec = both();
    let stored = codec.index(raw, &ctx(None)).unwrap_or_else(|e| panic!("{e:?}"));
    let mut current = stored.clone();
    for (key, value) in changes {
        current.0.insert(key, value.clone());
    }
    codec.merge(raw, &stored, &current, &ctx(None)).unwrap_or_else(|e| panic!("{e:?}"))
}

/// V6 (ruling 6; Review Focus 2): a changed `email` changes the `pref` EMAIL only and keeps the PHOTO and the other
/// emails; an empty `phone` removes the chosen TEL; a changed `familyName` keeps the other N parts; an Apple 3.0 card
/// gets its `type=pref` email and `X-ADDRESSBOOKSERVER-KIND`. No changed value: the stored bytes.
#[test]
fn merge_changes_only_the_changed_properties() {
    let raw = seed("card-pref");
    assert_eq!(merged(&raw, &[("email", json!("petra.new@example.test"))]), fixture("merge", "m01-email.vcf"));
    assert_eq!(merged(&raw, &[("phone", Value::Null)]), fixture("merge", "m02-phone.vcf"));
    assert_eq!(merged(&raw, &[("phone", json!(""))]), fixture("merge", "m02-phone.vcf"));
    assert_eq!(merged(&raw, &[("familyName", json!("Neu, Jr."))]), fixture("merge", "m03-family.vcf"));
    assert_eq!(merged(&raw, &[]), raw, "no change: the stored bytes");
    let apple = seed("apple-card");
    let changes = [("email", json!("johnny.new@example.test")), ("kind", json!("group"))];
    assert_eq!(merged(&apple, &changes), fixture("merge", "m04-apple.vcf"));
    let merged_text = merged(&raw, &[("email", json!("petra.new@example.test"))]);
    let index = both().index(&merged_text, &ctx(None)).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(index.0.get("email"), Some(&json!("petra.new@example.test")), "the merged text gives the web value");
}

/// V14 (R-C2): a cut text, a BEGIN with no END, two VCARDs, a text after the last END and a VCALENDAR are each 400
/// `valid-address-data`, in the scan and in the check. The twin: each seed card passes.
#[test]
fn a_scan_refuses_a_bad_structure() {
    let bad = ["s01-cut.vcf", "s02-begin-no-end.vcf", "s03-two-cards.vcf", "s04-after-end.vcf", "s05-vcalendar.vcf"];
    let mut wrong = Vec::new();
    for name in bad {
        let text = fixture("scan", name);
        match scan(&text) {
            Err(error) if (refusal(&error).0, refusal(&error).1) == (400, "valid-address-data") => {}
            other => wrong.push(format!("{name}: scan {other:?}")),
        }
        match both().check(&text, &ctx(None)) {
            Err(error) if (refusal(&error).0, refusal(&error).1) == (400, "valid-address-data") => {}
            Err(error) => wrong.push(format!("{name}: check {error:?}")),
            Ok(_) => wrong.push(format!("{name}: check passed")),
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    for name in SEED {
        assert!(scan(&seed(name)).is_ok(), "{name}");
    }
}

/// Spec 15, rulings 4 and 5: the check refuses a card with no UID and a 3.0 card with no FN (400 `valid-address-data`),
/// and a version that the entry does not serve (415 `supported-address-data`). The twin: the same card in a served version.
#[test]
fn the_check_refuses_by_the_preconditions() {
    let cases = [
        ("p03-no-uid.vcf", both(), (400, "valid-address-data")),
        ("p07-3.0-no-fn.vcf", both(), (400, "valid-address-data")),
        ("p06-version-2.1.vcf", both(), (415, "supported-address-data")),
        ("p01-new.vcf", codec(&[VCardVersion::V3_0]), (415, "supported-address-data")),
    ];
    for (name, codec, (status, local)) in cases {
        let error = codec.check(&fixture("put", name), &ctx(None)).err().unwrap_or_else(|| panic!("{name} passed"));
        assert_eq!((refusal(&error).0, refusal(&error).1), (status, local), "{name}");
    }
    assert!(codec(&[VCardVersion::V4_0]).check(&fixture("put", "p01-new.vcf"), &ctx(None)).is_ok());
}

/// A card text of the kind line `kind` and one MEMBER line for each UID of `uids`.
fn members_card(kind: &str, uids: impl Iterator<Item = String>) -> String {
    let mut text = format!("BEGIN:VCARD\r\nVERSION:4.0\r\nUID:many@example.test\r\nFN:Many\r\n{kind}");
    for uid in uids {
        text.push_str(&format!("MEMBER:urn:uuid:{uid}\r\n"));
    }
    text.push_str("END:VCARD\r\n");
    text
}

/// R-C5 and S3 (fix round 1): a group with `MAX_MEMBERS + 1` distinct members is 403 `dav_group_member_invalid`, the
/// answer of a member that names no card. The twins: `MAX_MEMBERS` distinct members pass the count, a UID that comes two
/// times counts one time, and a card that is not a group has no members to check.
#[test]
fn the_member_count_has_a_bound() {
    let uid = |at: usize| format!("{at:08}-0000-4000-8000-000000000000");
    let over = card(&members_card("KIND:group\r\n", (0..=MAX_MEMBERS).map(uid)));
    let error = checked_members(&over, false).err().unwrap_or_else(|| panic!("MAX_MEMBERS + 1 members passed"));
    assert_eq!(refusal(&error), (403, "need-privileges", "dav_group_member_invalid"));

    let full = checked_members(&card(&members_card("KIND:group\r\n", (0..MAX_MEMBERS).map(uid))), false);
    assert_eq!(full.map(|members| members.len()).ok(), Some(MAX_MEMBERS));
    let twice = (0..MAX_MEMBERS).map(uid).chain(std::iter::once(uid(0)));
    let twice = checked_members(&card(&members_card("KIND:group\r\n", twice)), false);
    assert_eq!(twice.map(|members| members.len()).ok(), Some(MAX_MEMBERS), "a UID two times counts one time");
    let apple = checked_members(&card(&members_card("X-ADDRESSBOOKSERVER-KIND:group\r\n", (0..2).map(uid))), false);
    assert_eq!(apple.ok(), Some(vec![uid(0), uid(1)]), "the 3.0 kind is a group too");
    let individual = checked_members(&card(&members_card("", (0..=MAX_MEMBERS).map(uid))), false);
    assert_eq!(individual.ok(), Some(Vec::new()), "a card that is not a group");
    // Fix round 2: a `kind` column of `group` makes a card with no kind line a group.
    let by_column = checked_members(&card(&members_card("", (0..2).map(uid))), true);
    assert_eq!(by_column.ok(), Some(vec![uid(0), uid(1)]), "a group by its kind column");
}

/// S3 (fix round 1, minor 6): a built line with non-ASCII text folds at a character boundary: each physical line has
/// at most 75 octets, and the unfolded line is the value.
#[test]
fn a_built_line_folds_at_a_character_boundary() {
    let name = "é".repeat(100);
    let values = values_of(&json!({ "uid": "fold@example.test", "fullName": name, "kind": "individual" }));
    let built = both().build(&values, &ctx(None));
    let physical: Vec<&str> = built.split("\r\n").filter(|line| !line.is_empty()).collect();
    assert!(!physical.is_empty());
    assert!(physical.iter().all(|line| line.len() <= 75), "{physical:#?}");
    assert!(physical.iter().filter(|line| line.starts_with(' ')).count() >= 2, "the FN line is folded: {physical:#?}");
    assert!(lines(&built).contains(&format!("FN:{name}")), "{built}");
}

/// A known gap of `calcard` (concern 3 of Task 3): a quoted `TYPE="home,pref"` loses `pref`, because the parser splits
/// the quoted list and keeps only the known `VCardType` values (`vendor/calcard/src/vcard/parser.rs`), and `pref` is not
/// one. So that EMAIL is not the chosen one, and the first EMAIL is. Index, merge and convert use the same parse, so
/// they agree. The twin: `TYPE=pref` as its own parameter (the Apple form) is kept, and that EMAIL is chosen. When
/// `calcard` keeps the quoted `pref`, this test fails: then change it to expect the second EMAIL.
#[test]
fn a_quoted_type_list_loses_pref() {
    let text = |params: &str| {
        format!(
            "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:quoted@example.test\r\nFN:Quoted\r\nEMAIL:first@example.test\r\n\
             EMAIL;{params}:second@example.test\r\nEND:VCARD\r\n"
        )
    };
    let email = |params: &str| {
        let index = index_of(&card(&text(params))).unwrap_or_else(|e| panic!("{params}: {e:?}"));
        index.values.0.get("email").cloned()
    };
    assert_eq!(email("TYPE=\"home,pref\""), Some(json!("first@example.test")), "the gap: the quoted pref is lost");
    assert_eq!(email("TYPE=home;TYPE=pref"), Some(json!("second@example.test")), "the twin");
}
