//! The filter of `addressbook-query` and the `address-data` of its answer (plan dav-4, Task 4, F5-F11; spec 15; RFC 6352
//! 8.6, 10.4, 10.5; rulings 9, 10, R-C1; S3, S6). Each `.vcf` input and each expected text is a file in
//! `tests/fixtures/vcard/filter/`. The filters are request bodies in the tests.
use std::path::Path;

use calcard::vcard::{VCard, VCardVersion};
use calcard::{Entry, Parser};
use ferrobase_pkg_dav::caldav::filter::{MAX_FILTER_ELEMENTS, MAX_TEXT_MATCH_BYTES};
use ferrobase_pkg_dav::carddav::address_data::{AddressDataRequest, render_card};
use ferrobase_pkg_dav::carddav::filter::{CardFilter, Collation, MatchType, Test, card_matches, parse_card_filter};
use ferrobase_pkg_dav::xml::XmlLimits;
use ferrobase_pkg_dav::{DavError, Precondition};

const LIMITS: XmlLimits = XmlLimits { max_bytes: 1_048_576, max_depth: 64 };

/// The text of the fixture `name`, with CRLF line ends as a client sends them (the files have LF).
fn text(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/vcard/filter").join(name);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    text.replace("\r\n", "\n").replace('\n', "\r\n")
}

/// The seed card `name` of the example package `contacts`, with CRLF.
fn seed(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example/packages/contacts/seed-assets").join(name);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    text.replace("\r\n", "\n").replace('\n', "\r\n")
}

fn card(text: &str) -> VCard {
    match Parser::new(text).entry() {
        Entry::VCard(card) => card,
        other => panic!("not a vCard: {other:?}"),
    }
}

/// An `addressbook-query` body with `prop` in `D:prop` and the inner XML `filter` of a `CARD:filter` with the
/// attributes `attrs`.
fn body(prop: &str, attrs: &str, filter: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?><C:addressbook-query xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:carddav"><D:prop><D:getetag/>{prop}</D:prop><C:filter{attrs}>{filter}</C:filter></C:addressbook-query>"#
    )
}

fn parsed(xml: &str) -> CardFilter {
    parse_card_filter(xml, LIMITS).unwrap_or_else(|e| panic!("the filter is refused: {e:?}\n{xml}")).0
}

/// The answer of the filter `filter` (the inner XML of `CARD:filter`, with `attrs`) for the card text `text`.
fn matches_with(text: &str, attrs: &str, filter: &str) -> bool {
    card_matches(&card(text), &parsed(&body("", attrs, filter)))
}

/// A `prop-filter` of `name` with one `text-match` of `value` and the attributes `attrs`.
fn text_filter(name: &str, attrs: &str, value: &str) -> String {
    format!(r#"<C:prop-filter name="{name}"><C:text-match{attrs}>{value}</C:text-match></C:prop-filter>"#)
}

fn refusal(xml: &str) -> DavError {
    match parse_card_filter(xml, LIMITS) {
        Ok(_) => panic!("the filter is not refused: {xml}"),
        Err(error) => error,
    }
}

/// F5 (RFC 6352 10.5.4; spec 15): each match type and each collation on the FN `Zoë Ångström`. `i;unicode-casemap`
/// matches `zoë` and `ÅNGSTRÖM`; `i;octet` does not; `i;ascii-casemap` folds the ASCII letters only.
#[test]
fn each_match_type_and_collation() {
    let zoe = text("f01-zoe.vcf");
    let cases: [(&str, &str, bool); 16] = [
        (r#" collation="i;octet" match-type="equals""#, "Zoë Ångström", true),
        (r#" collation="i;octet" match-type="equals""#, "zoë ångström", false),
        (r#" collation="i;octet" match-type="equals""#, "Zoë", false),
        (r#" collation="i;unicode-casemap" match-type="equals""#, "ZOË ÅNGSTRÖM", true),
        (r#" collation="i;unicode-casemap" match-type="contains""#, "zoë", true),
        (r#" collation="i;unicode-casemap" match-type="contains""#, "ångström", true),
        (r#" collation="i;octet" match-type="contains""#, "zoë", false),
        (r#" collation="i;octet" match-type="contains""#, "oë Å", true),
        (r#" collation="i;unicode-casemap" match-type="starts-with""#, "zo", true),
        (r#" collation="i;unicode-casemap" match-type="starts-with""#, "ångström", false),
        (r#" collation="i;unicode-casemap" match-type="ends-with""#, "STRÖM", true),
        (r#" collation="i;unicode-casemap" match-type="ends-with""#, "zoë", false),
        (r#" collation="i;ascii-casemap" match-type="contains""#, "ZO", true),
        (r#" collation="i;ascii-casemap" match-type="contains""#, "ÅNGSTRÖM", false),
        (r#" collation="i;ascii-casemap" match-type="equals""#, "zoë ångström", false),
        (r#" collation="i;ascii-casemap" match-type="starts-with""#, "zOë", true),
    ];
    for (attrs, value, want) in cases {
        assert_eq!(matches_with(&zoe, "", &text_filter("FN", attrs, value)), want, "{attrs} {value}");
    }
    let filter = parsed(&body("", "", &text_filter("FN", r#" collation="i;octet" match-type="ends-with""#, "ström")));
    let text = &filter.props[0].texts[0];
    assert_eq!((text.collation, text.match_type, text.negate), (Collation::Octet, MatchType::EndsWith, false));
}

/// F6 (RFC 6352 10.5.1, 10.5.4): `test="anyof"` (the default) and `allof` on the filter and on a `prop-filter`, the
/// `negate-condition` of a `text-match` and `is-not-defined`. A `prop-filter` holds when one property of its name holds
/// its conditions; an empty filter matches each card.
#[test]
fn anyof_allof_and_negate() {
    let zoe = text("f01-zoe.vcf");
    let fn_nobody = text_filter("FN", "", "nobody");
    let email_zoe = text_filter("EMAIL", "", "zoe");
    let pair = format!("{fn_nobody}{email_zoe}");
    assert!(matches_with(&zoe, "", &pair), "anyof is the default");
    assert!(matches_with(&zoe, r#" test="anyof""#, &pair));
    assert!(!matches_with(&zoe, r#" test="allof""#, &pair));
    assert!(matches_with(&zoe, r#" test="allof""#, &format!("{}{email_zoe}", text_filter("FN", "", "Zoë"))));
    assert_eq!(parsed(&body("", r#" test="allof""#, &pair)).test, Test::AllOf);

    assert!(matches_with(&zoe, "", &text_filter("FN", r#" negate-condition="yes""#, "nobody")));
    assert!(!matches_with(&zoe, "", &text_filter("FN", r#" negate-condition="yes""#, "Zoë")));
    assert!(matches_with(&zoe, "", &text_filter("FN", r#" negate-condition="no""#, "Zoë")));

    let both = |test: &str, second: &str| {
        format!(
            r#"<C:prop-filter name="EMAIL" test="{test}"><C:text-match>zoe</C:text-match><C:text-match match-type="ends-with">{second}</C:text-match></C:prop-filter>"#
        )
    };
    assert!(matches_with(&zoe, "", &both("allof", "work@example.test")), "one EMAIL holds both");
    assert!(!matches_with(&zoe, "", &both("allof", "home.example")), "no EMAIL holds both");
    assert!(matches_with(&zoe, "", &both("anyof", "home.example")), "one EMAIL holds one");

    assert!(matches_with(&zoe, "", r#"<C:prop-filter name="TITLE"><C:is-not-defined/></C:prop-filter>"#));
    assert!(!matches_with(&zoe, "", r#"<C:prop-filter name="FN"><C:is-not-defined/></C:prop-filter>"#));
    assert!(matches_with(&zoe, "", r#"<C:prop-filter name="nickname"/>"#), "a prop-filter with no condition: the property is there");
    assert!(!matches_with(&zoe, "", r#"<C:prop-filter name="TITLE"/>"#));
    assert!(matches_with(&zoe, "", ""), "an empty filter matches each card");
}

/// F7 (RFC 6352 10.5.2): a `param-filter` of `TYPE` on EMAIL: `TYPE=work` matches; with a `text-match` of the email in
/// the same `prop-filter` (`allof`), only the work email holds both. `is-not-defined` and a `param-filter` with no
/// condition. Apple's `type=INTERNET;type=WORK` matches `work` in `i;unicode-casemap`.
#[test]
fn param_filters() {
    let zoe = text("f01-zoe.vcf");
    let param =
        |inner: &str| format!(r#"<C:prop-filter name="EMAIL"><C:param-filter name="TYPE">{inner}</C:param-filter></C:prop-filter>"#);
    assert!(matches_with(&zoe, "", &param(r#"<C:text-match match-type="equals">work</C:text-match>"#)));
    assert!(!matches_with(&zoe, "", &param(r#"<C:text-match match-type="equals">school</C:text-match>"#)));
    assert!(matches_with(&zoe, "", &param("")), "a param-filter with no condition: the parameter is there");
    assert!(matches_with(&zoe, "", &param("<C:is-not-defined/>")), "the third EMAIL has no TYPE");
    let fn_type = r#"<C:prop-filter name="FN"><C:param-filter name="TYPE"><C:is-not-defined/></C:param-filter></C:prop-filter>"#;
    assert!(matches_with(&zoe, "", fn_type));
    let with_email = |email: &str| {
        format!(
            r#"<C:prop-filter name="EMAIL" test="allof"><C:text-match>{email}</C:text-match><C:param-filter name="TYPE"><C:text-match match-type="equals">work</C:text-match></C:param-filter></C:prop-filter>"#
        )
    };
    assert!(matches_with(&zoe, "", &with_email("zoe.work@")));
    assert!(!matches_with(&zoe, "", &with_email("zoe@")), "the home email has no TYPE=work");
    let apple = seed("apple-card.vcf");
    assert!(matches_with(&apple, "", &param(r#"<C:text-match match-type="equals">work</C:text-match>"#)));
    assert!(!matches_with(&apple, "", &param(r#"<C:text-match collation="i;octet" match-type="equals">work</C:text-match>"#)));
}

/// The two `addressbook-query` bodies of RFC 6352 8.6.3 and 8.6.4, as the RFC gives them.
const RFC_NICKNAME: &str = r#"<?xml version="1.0" encoding="utf-8" ?>
<C:addressbook-query xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:carddav">
  <D:prop>
    <D:getetag/>
    <C:address-data>
      <C:prop name="VERSION"/>
      <C:prop name="UID"/>
      <C:prop name="NICKNAME"/>
      <C:prop name="EMAIL"/>
      <C:prop name="FN"/>
    </C:address-data>
  </D:prop>
  <C:filter>
    <C:prop-filter name="NICKNAME">
      <C:text-match collation="i;unicode-casemap" match-type="equals">me</C:text-match>
    </C:prop-filter>
  </C:filter>
</C:addressbook-query>"#;

const RFC_NAME_OR_EMAIL: &str = r#"<?xml version="1.0" encoding="utf-8" ?>
<C:addressbook-query xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:carddav">
  <D:prop>
    <D:getetag/>
    <C:address-data>
      <C:prop name="VERSION"/>
      <C:prop name="UID"/>
      <C:prop name="NICKNAME"/>
      <C:prop name="EMAIL"/>
      <C:prop name="FN"/>
    </C:address-data>
  </D:prop>
  <C:filter test="anyof">
    <C:prop-filter name="FN">
      <C:text-match collation="i;unicode-casemap" match-type="contains">daboo</C:text-match>
    </C:prop-filter>
    <C:prop-filter name="EMAIL">
      <C:text-match collation="i;unicode-casemap" match-type="contains">daboo</C:text-match>
    </C:prop-filter>
  </C:filter>
</C:addressbook-query>"#;

/// F8 (RFC 6352 8.6.3, 8.6.4): the examples of the RFC. The NICKNAME query finds the card of Cyrus Daboo only, and its
/// `address-data` is the partial card of the RFC answer (the TEL leaves); the FN-or-EMAIL query finds that card and the
/// card whose EMAIL holds `daboo`, not the third.
#[test]
fn the_examples_of_rfc_6352() {
    let cards: Vec<(&str, String)> = ["f02-daboo.vcf", "f03-bernard.vcf", "f04-york.vcf"].iter().map(|name| (*name, text(name))).collect();
    let (nickname, request, limit) = parse_card_filter(RFC_NICKNAME, LIMITS).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(limit, None);
    let found: Vec<&str> = cards.iter().filter(|(_, text)| card_matches(&card(text), &nickname)).map(|(name, _)| *name).collect();
    assert_eq!(found, ["f02-daboo.vcf"]);
    let names = ["VERSION", "UID", "NICKNAME", "EMAIL", "FN"].map(str::to_string).to_vec();
    assert_eq!(request, AddressDataRequest { props: Some(names), version: None });
    let daboo = text("f02-daboo.vcf");
    assert_eq!(render_card(&daboo, &card(&daboo), &request), text("f02-daboo-partial.vcf"));

    let (either, _, _) = parse_card_filter(RFC_NAME_OR_EMAIL, LIMITS).unwrap_or_else(|e| panic!("{e:?}"));
    let found: Vec<&str> = cards.iter().filter(|(_, text)| card_matches(&card(text), &either)).map(|(name, _)| *name).collect();
    assert_eq!(found, ["f02-daboo.vcf", "f04-york.vcf"]);
}

/// F9 (RFC 6352 10.4.2; spec 15): `address-data` with `prop name="EMAIL"` gives VERSION, UID, FN (vCard asks for them)
/// and the EMAILs only, as stored (a group prefix and a folded line kept as they are); `allprop`, and no `prop`, give
/// the text byte for byte. A `version` of the other vCard version converts the selected card. The `limit` of the body is
/// read.
#[test]
fn render_selected_properties() {
    let rita = text("f05-render.vcf");
    let parsed_card = card(&rita);
    let email = AddressDataRequest { props: Some(vec!["EMAIL".to_string()]), version: None };
    assert_eq!(render_card(&rita, &parsed_card, &email), text("f05-render-email.vcf"));
    assert_eq!(render_card(&rita, &parsed_card, &AddressDataRequest::default()), rita);
    let same = AddressDataRequest { props: None, version: Some(VCardVersion::V4_0) };
    assert_eq!(render_card(&rita, &parsed_card, &same), rita, "the stored version: byte for byte");

    let three = AddressDataRequest { props: Some(vec!["EMAIL".to_string()]), version: Some(VCardVersion::V3_0) };
    let converted = render_card(&rita, &parsed_card, &three);
    let lines: Vec<&str> = converted.split("\r\n").filter(|line| !line.is_empty()).collect();
    assert!(lines.contains(&"VERSION:3.0") && lines.contains(&"FN:Rita Render"), "{converted}");
    assert_eq!(lines.iter().filter(|line| line.contains("EMAIL")).count(), 2, "{converted}");
    assert!(lines.iter().any(|line| line.contains("EMAIL") && line.to_ascii_lowercase().contains("type=pref")), "{converted}");
    assert!(!converted.contains("TEL") && !converted.contains("NOTE") && !converted.contains("PREF=1"), "{converted}");

    let xml = r#"<?xml version="1.0" encoding="utf-8"?><C:addressbook-query xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:carddav"><D:prop><C:address-data content-type="text/vcard" version="3.0"><C:allprop/></C:address-data></D:prop><C:filter/><C:limit><C:nresults>2</C:nresults></C:limit></C:addressbook-query>"#;
    let (filter, request, limit) = parse_card_filter(xml, LIMITS).unwrap_or_else(|e| panic!("{e:?}"));
    assert!(filter.props.is_empty());
    assert_eq!((request, limit), (AddressDataRequest { props: None, version: Some(VCardVersion::V3_0) }, Some(2)));
}

/// F10 (RFC 6352 10.5.4): the default collation of a card filter is `i;unicode-casemap`, not the `i;ascii-casemap` of
/// CalDAV: a `text-match` with no `collation` matches `ÅNGSTRÖM` in `Zoë Ångström`; the twin with `i;ascii-casemap`
/// does not.
#[test]
fn the_default_collation_is_unicode_casemap() {
    let zoe = text("f01-zoe.vcf");
    let filter = parsed(&body("", "", &text_filter("FN", "", "ÅNGSTRÖM")));
    assert_eq!(filter.props[0].texts[0].collation, Collation::UnicodeCasemap);
    assert_eq!(filter.props[0].texts[0].match_type, MatchType::Contains);
    assert!(card_matches(&card(&zoe), &filter));
    assert!(!matches_with(&zoe, "", &text_filter("FN", r#" collation="i;ascii-casemap""#, "ÅNGSTRÖM")));
    let param =
        r#"<C:prop-filter name="EMAIL"><C:param-filter name="TYPE"><C:text-match>WORK</C:text-match></C:param-filter></C:prop-filter>"#;
    assert_eq!(parsed(&body("", "", param)).props[0].params[0].text.as_ref().map(|text| text.collation), Some(Collation::UnicodeCasemap));
}

/// F11 (S3; plan dav-3 S17): a filter of more than `MAX_FILTER_ELEMENTS` elements, and a `text-match` of more than
/// `MAX_TEXT_MATCH_BYTES` bytes, is 403 `supported-filter` `dav_filter_too_large`; the twins at the caps pass. An
/// unknown collation is 403 `supported-collation`; an unknown element, attribute value or namespace in the filter is
/// 400 `valid-filter` (S6); the twins pass.
#[test]
fn a_filter_over_the_caps_is_403() {
    let too_large =
        DavError::Status { status: 403, precondition: Some(Precondition::carddav("supported-filter")), code: "dav_filter_too_large" };
    let one = r#"<C:prop-filter name="FN"/>"#;
    assert_eq!(parsed(&body("", "", &one.repeat(MAX_FILTER_ELEMENTS))).props.len(), MAX_FILTER_ELEMENTS);
    assert_eq!(refusal(&body("", "", &one.repeat(MAX_FILTER_ELEMENTS + 1))), too_large);
    let nested =
        |count: usize| format!(r#"<C:prop-filter name="EMAIL">{}</C:prop-filter>"#, "<C:text-match>x</C:text-match>".repeat(count));
    assert_eq!(parsed(&body("", "", &nested(MAX_FILTER_ELEMENTS - 1))).props[0].texts.len(), MAX_FILTER_ELEMENTS - 1);
    assert_eq!(refusal(&body("", "", &nested(MAX_FILTER_ELEMENTS))), too_large);
    let long = |bytes: usize| text_filter("FN", "", &"x".repeat(bytes));
    assert_eq!(parsed(&body("", "", &long(MAX_TEXT_MATCH_BYTES))).props[0].texts[0].value.len(), MAX_TEXT_MATCH_BYTES);
    assert_eq!(refusal(&body("", "", &long(MAX_TEXT_MATCH_BYTES + 1))), too_large);

    let collation = DavError::Status {
        status: 403,
        precondition: Some(Precondition::carddav("supported-collation")),
        code: "dav_collation_unsupported",
    };
    assert_eq!(refusal(&body("", "", &text_filter("FN", r#" collation="i;basic""#, "x"))), collation);
    let invalid = DavError::Status { status: 400, precondition: Some(Precondition::carddav("valid-filter")), code: "dav_filter_invalid" };
    let bad = [
        r#"<C:prop-filter name="FN"><C:time-range start="20260101T000000Z"/></C:prop-filter>"#.to_string(),
        r#"<C:comp-filter name="VCARD"/>"#.to_string(),
        r#"<C:prop-filter name="FN"><D:href>x</D:href></C:prop-filter>"#.to_string(),
        text_filter("FN", r#" match-type="like""#, "x"),
        text_filter("FN", r#" negate-condition="maybe""#, "x"),
        r#"<C:prop-filter name="FN" test="oneof"/>"#.to_string(),
        r#"<C:prop-filter name="FN"><C:is-not-defined/><C:text-match>x</C:text-match></C:prop-filter>"#.to_string(),
        r#"<C:prop-filter name=""/>"#.to_string(),
    ];
    for filter in &bad {
        assert_eq!(refusal(&body("", "", filter)), invalid, "{filter}");
    }
    assert_eq!(refusal(&body("", r#" test="none""#, one)), invalid);
    for filter in [text_filter("FN", r#" match-type="starts-with" negate-condition="yes""#, "x"), one.to_string()] {
        assert_eq!(parsed(&body("", "", &filter)).props.len(), 1, "the twin: {filter}");
    }
}
