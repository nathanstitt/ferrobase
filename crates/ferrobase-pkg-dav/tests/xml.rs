//! The XML reader with limits, the multistatus writer and the error body (spec 13.2, 20.1, 20.2, 21).
use std::path::Path;

use axum::body::to_bytes;
use axum::response::Response;
use ferrobase_pkg_dav::xml::names::{NS_APPLE, NS_CALDAV, NS_CALSERVER, NS_CARDDAV, NS_DAV};
use ferrobase_pkg_dav::xml::{
    MsResponse, Multistatus, PatchOp, PropName, PropRequest, PropStat, PropValue, RequestBody, XmlLimits, XmlValue, read_body,
};
use ferrobase_pkg_dav::{DavError, Precondition};

const LIMITS: XmlLimits = XmlLimits { max_bytes: 1_048_576, max_depth: 64 };

fn fixture(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/xml").join(name);
    std::fs::read(&path).unwrap_or_else(|error| panic!("fixture {name}: {error}"))
}

fn read(name: &str) -> Result<Option<RequestBody>, DavError> {
    read_body(&fixture(name), LIMITS)
}

fn name(ns: &str, local: &str) -> PropName {
    PropName::new(ns, local)
}

fn xml_value(xml: &str) -> XmlValue {
    XmlValue { xml: xml.to_string(), lang: None }
}

const ROOT: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?><D:multistatus xmlns:D=\"DAV:\" \
    xmlns:C=\"urn:ietf:params:xml:ns:caldav\" xmlns:CARD=\"urn:ietf:params:xml:ns:carddav\" \
    xmlns:CS=\"http://calendarserver.org/ns/\" xmlns:A=\"http://apple.com/ns/ical/\" xmlns:F=\"urn:ferrobase:dav\">";

fn refusal(code: &'static str) -> DavError {
    DavError::Status { status: 400, precondition: None, code }
}

async fn text(response: Response) -> String {
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap_or_default();
    String::from_utf8(bytes.to_vec()).unwrap_or_default()
}

#[test]
fn propfind_bodies_parse() {
    assert_eq!(read("propfind-allprop.xml"), Ok(Some(RequestBody::Propfind(PropRequest::AllProp { include: vec![] }))));
    assert_eq!(
        read("propfind-allprop-include.xml"),
        Ok(Some(RequestBody::Propfind(PropRequest::AllProp {
            include: vec![name(NS_CALDAV, "calendar-home-set"), name(NS_DAV, "current-user-principal")],
        })))
    );
    assert_eq!(read("propfind-propname.xml"), Ok(Some(RequestBody::Propfind(PropRequest::PropName))));
    assert_eq!(
        read("propfind-prop.xml"),
        Ok(Some(RequestBody::Propfind(PropRequest::Prop(vec![
            name(NS_DAV, "displayname"),
            name(NS_CALDAV, "calendar-description"),
            name(NS_CARDDAV, "addressbook-description"),
            name(NS_CALSERVER, "getctag"),
            name("urn:example:x", "unknown-thing"),
        ]))))
    );
    assert_eq!(read_body(b"", LIMITS), Ok(None));
    assert_eq!(read_body(b" \r\n ", LIMITS), Ok(None));
}

#[test]
fn proppatch_keeps_the_order() {
    let Ok(Some(RequestBody::Proppatch(ops))) = read("proppatch.xml") else {
        panic!("a proppatch body was expected");
    };
    assert_eq!(
        ops,
        vec![
            PatchOp::Set(name(NS_CALDAV, "calendar-description"), xml_value("First")),
            PatchOp::Remove(name("urn:example:x", "gone")),
            PatchOp::Set(
                name("urn:example:x", "note"),
                xml_value("a <b xmlns=\"urn:example:x\" k=\"v\">t &amp; u</b><c xmlns=\"urn:example:y\"/>")
            ),
        ]
    );
}

fn padded(body: &str, total: usize) -> Vec<u8> {
    let mut bytes = body.as_bytes().to_vec();
    bytes.resize(total, b' ');
    bytes
}

fn nested(depth: usize) -> Vec<u8> {
    let mut text = String::from("<r xmlns=\"urn:example:x\">");
    for _ in 1..depth {
        text.push_str("<e>");
    }
    for _ in 1..depth {
        text.push_str("</e>");
    }
    text.push_str("</r>");
    text.into_bytes()
}

#[test]
fn limits_refuse_big_and_deep_bodies() {
    let limits = XmlLimits { max_bytes: 200, max_depth: 5 };
    let body = "<D:propfind xmlns:D=\"DAV:\"><D:allprop/></D:propfind>";
    assert_eq!(read_body(&padded(body, 200), limits), Ok(Some(RequestBody::Propfind(PropRequest::AllProp { include: vec![] }))));
    assert_eq!(read_body(&padded(body, 201), limits), Err(refusal("dav_xml_too_large")));
    // A body over the byte limit is refused before it is parsed: it need not be XML at all.
    assert_eq!(read_body(&vec![b'x'; 201], limits), Err(refusal("dav_xml_too_large")));

    assert!(matches!(read_body(&nested(5), limits), Ok(Some(RequestBody::Other { .. }))));
    assert_eq!(read_body(&nested(6), limits), Err(refusal("dav_xml_too_deep")));
    // An empty element counts its own level.
    assert_eq!(read_body(b"<r xmlns=\"u\"><a><b><c><d><e/></d></c></b></a></r>", limits), Err(refusal("dav_xml_too_deep")));
    assert!(matches!(read_body(b"<r xmlns=\"u\"><a><b><c><d/></c></b></a></r>", limits), Ok(Some(RequestBody::Other { .. }))));
}

#[test]
fn doctype_and_entities_are_refused() {
    assert_eq!(read("billion-laughs.xml"), Err(refusal("dav_xml_invalid")));
    assert_eq!(read("doctype-only.xml"), Err(refusal("dav_xml_invalid")));
    assert_eq!(read("entity-undefined.xml"), Err(refusal("dav_xml_invalid")));
    let Ok(Some(RequestBody::Proppatch(ops))) = read("entities-predefined.xml") else {
        panic!("a proppatch body was expected");
    };
    assert_eq!(ops, vec![PatchOp::Set(name(NS_DAV, "displayname"), xml_value("a &amp; b &lt; c A"))]);
    assert_eq!(read_body(b"<a><b></a>", LIMITS), Err(refusal("dav_xml_invalid")));
    assert_eq!(read_body(&[0xff, 0xfe, b'<'], LIMITS), Err(refusal("dav_xml_invalid")));
    assert_eq!(read_body(b"<x:a/>", LIMITS), Err(refusal("dav_xml_invalid")));
}

fn resp_props() -> MsResponse {
    MsResponse::Props {
        href: "/dav/cal/work/".to_string(),
        propstats: vec![
            PropStat {
                status: 200,
                props: vec![
                    (name(NS_DAV, "displayname"), PropValue::Text("<&\"".to_string())),
                    (name(NS_DAV, "resourcetype"), PropValue::ResourceType(vec![name(NS_DAV, "collection"), name(NS_CALDAV, "calendar")])),
                    (name(NS_CALSERVER, "getctag"), PropValue::Text("t1".to_string())),
                    (name(NS_CALDAV, "calendar-home-set"), PropValue::Href("/dav/cal/".to_string())),
                ],
                error: None,
            },
            PropStat {
                status: 404,
                props: vec![(name(NS_APPLE, "calendar-color"), PropValue::Empty), (name("urn:example:x", "x"), PropValue::Empty)],
                error: None,
            },
        ],
    }
}

#[test]
fn a_multistatus_is_written_exactly() {
    let multistatus = Multistatus {
        responses: vec![
            resp_props(),
            MsResponse::Status {
                href: "/dav/cal/gone.ics".to_string(),
                status: 403,
                error: Some(Precondition { ns: NS_CALDAV, local: "supported-calendar-component", hrefs: vec!["/dav/cal/".to_string()] }),
            },
        ],
        sync_token: Some("http://x/sync/1".to_string()),
    };
    assert_eq!(multistatus.to_bytes(), fixture("multistatus.expected.xml"));

    let response = multistatus.to_response();
    assert_eq!(response.status().as_u16(), 207);
    assert_eq!(response.headers().get("content-type").and_then(|value| value.to_str().ok()), Some("application/xml; charset=\"utf-8\""));

    let escaped =
        Multistatus { responses: vec![MsResponse::Status { href: "/a<&\"b".to_string(), status: 404, error: None }], sync_token: None };
    let body = String::from_utf8(escaped.to_bytes()).unwrap_or_default();
    assert!(body.contains("<D:href>/a&lt;&amp;&quot;b</D:href>"), "{body}");
    assert!(!body.contains("sync-token"), "{body}");
}

#[tokio::test]
async fn an_error_body_has_the_precondition_and_the_code() {
    let finite = DavError::Status {
        status: 403,
        precondition: Some(Precondition { ns: NS_DAV, local: "propfind-finite-depth", hrefs: vec![] }),
        code: "propfind_finite_depth",
    };
    let response = finite.into_response();
    assert_eq!(response.status().as_u16(), 403);
    assert_eq!(response.headers().get("content-type").and_then(|value| value.to_str().ok()), Some("application/xml; charset=\"utf-8\""));
    assert_eq!(
        text(response).await,
        "<?xml version=\"1.0\" encoding=\"utf-8\"?><D:error xmlns:D=\"DAV:\" xmlns:F=\"urn:ferrobase:dav\">\
         <D:propfind-finite-depth/><F:code>propfind_finite_depth</F:code></D:error>"
    );

    let with_hrefs = DavError::Status {
        status: 409,
        precondition: Some(Precondition { ns: NS_CALDAV, local: "no-uid-conflict", hrefs: vec!["/a&b".to_string()] }),
        code: "no_uid_conflict",
    };
    assert_eq!(
        text(with_hrefs.into_response()).await,
        "<?xml version=\"1.0\" encoding=\"utf-8\"?><D:error xmlns:D=\"DAV:\" xmlns:F=\"urn:ferrobase:dav\">\
         <C:no-uid-conflict xmlns:C=\"urn:ietf:params:xml:ns:caldav\"><D:href>/a&amp;b</D:href></C:no-uid-conflict>\
         <F:code>no_uid_conflict</F:code></D:error>"
    );

    let failed = DavError::HookFailed { error_id: "e-1<2".to_string() }.into_response();
    assert_eq!(failed.status().as_u16(), 500);
    assert_eq!(
        text(failed).await,
        "<?xml version=\"1.0\" encoding=\"utf-8\"?><D:error xmlns:D=\"DAV:\" xmlns:F=\"urn:ferrobase:dav\">\
         <F:code>dav_hook_failed</F:code><F:error-id>e-1&lt;2</F:error-id></D:error>"
    );

    let refused = DavError::HookRefused { status: 507, reason: "over quota".to_string() }.into_response();
    assert_eq!(refused.status().as_u16(), 507);
    assert!(text(refused).await.contains("<F:code>dav_hook_refused</F:code>"));

    let unauthorized = DavError::Unauthorized { realm: "Ferrobase".to_string() }.into_response();
    assert_eq!(unauthorized.status().as_u16(), 401);
    assert_eq!(
        unauthorized.headers().get("www-authenticate").and_then(|value| value.to_str().ok()),
        Some("Basic realm=\"Ferrobase\", charset=\"UTF-8\"")
    );

    let throttled = DavError::Throttled { retry_after: 7 }.into_response();
    assert_eq!(throttled.status().as_u16(), 429);
    assert_eq!(throttled.headers().get("retry-after").and_then(|value| value.to_str().ok()), Some("7"));

    let busy = DavError::Busy { retry_after: 3 }.into_response();
    assert_eq!(busy.status().as_u16(), 503);
    assert_eq!(busy.headers().get("retry-after").and_then(|value| value.to_str().ok()), Some("3"));

    assert_eq!(DavError::NotImplemented.into_response().status().as_u16(), 501);
}

#[test]
fn sync_and_lock_bodies_parse() {
    assert_eq!(
        read("sync-no-token.xml"),
        Ok(Some(RequestBody::SyncCollection { token: None, level: "1".to_string(), limit: None, props: vec![name(NS_DAV, "getetag")] }))
    );
    assert_eq!(
        read("sync-token-limit.xml"),
        Ok(Some(RequestBody::SyncCollection {
            token: Some("http://example.com/sync/42".to_string()),
            level: "1".to_string(),
            limit: Some(10),
            props: vec![name(NS_DAV, "getetag"), name(NS_CALDAV, "calendar-data")],
        }))
    );
    assert_eq!(
        read("lockinfo-exclusive.xml"),
        Ok(Some(RequestBody::LockInfo { exclusive: true, owner: Some("<href xmlns=\"DAV:\">mailto:a@example.com</href>".to_string()) }))
    );
    assert_eq!(read("lockinfo-shared.xml"), Ok(Some(RequestBody::LockInfo { exclusive: false, owner: None })));
}

#[test]
fn other_bodies_keep_their_root_and_text() {
    let Ok(Some(RequestBody::Other { root, raw })) = read("other-report.xml") else {
        panic!("an other body was expected");
    };
    assert_eq!(root, name(NS_DAV, "report"));
    assert_eq!(raw.as_bytes(), fixture("other-report.xml").as_slice());
}

#[test]
fn an_extended_mkcol_parses() {
    let body = b"<D:mkcol xmlns:D=\"DAV:\" xmlns:C=\"urn:ietf:params:xml:ns:caldav\"><D:set><D:prop>\
        <D:resourcetype><D:collection/><C:calendar/></D:resourcetype><D:displayname>Work</D:displayname>\
        </D:prop></D:set></D:mkcol>";
    assert_eq!(
        read_body(body, LIMITS),
        Ok(Some(RequestBody::Mkcol {
            resource_types: vec![name(NS_DAV, "collection"), name(NS_CALDAV, "calendar")],
            set: vec![(name(NS_DAV, "displayname"), xml_value("Work"))],
        }))
    );
}

const B_ELEMENT: &str = "Bonjour <b xmlns=\"urn:example:x\" xmlns:p1=\"urn:example:y\" p1:attr=\"1\" k=\"v\" xml:lang=\"de\">Welt</b>";

#[test]
fn a_dead_value_keeps_attributes_and_the_language() {
    let Ok(Some(RequestBody::Proppatch(ops))) = read("proppatch-attrs.xml") else {
        panic!("a proppatch body was expected");
    };
    assert_eq!(
        ops,
        vec![
            PatchOp::Set(name("urn:example:x", "note"), XmlValue { xml: B_ELEMENT.to_string(), lang: Some("fr".to_string()) }),
            PatchOp::Set(name("urn:example:x", "other"), XmlValue { xml: String::new(), lang: Some("en".to_string()) }),
        ]
    );
}

#[test]
fn a_dead_value_round_trips_through_a_multistatus() {
    let Ok(Some(RequestBody::Proppatch(ops))) = read("proppatch-attrs.xml") else {
        panic!("a proppatch body was expected");
    };
    let Some(PatchOp::Set(property, value)) = ops.into_iter().next() else {
        panic!("a set was expected");
    };
    let multistatus = Multistatus {
        responses: vec![MsResponse::Props {
            href: "/r".to_string(),
            propstats: vec![PropStat { status: 200, props: vec![(property, PropValue::Dead(value))], error: None }],
        }],
        sync_token: None,
    };
    let expected = format!(
        "{ROOT}<D:response><D:href>/r</D:href><D:propstat><D:prop><note xmlns=\"urn:example:x\" xml:lang=\"fr\">{B_ELEMENT}</note>\
         </D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>"
    );
    assert_eq!(String::from_utf8(multistatus.to_bytes()).unwrap_or_default(), expected);
}

#[test]
fn an_attribute_with_an_unbound_prefix_is_refused() {
    assert_eq!(read_body(b"<D:x xmlns:D=\"DAV:\" foo:a=\"1\"/>", LIMITS), Err(refusal("dav_xml_invalid")));
}

#[test]
fn illegal_characters_are_refused_by_the_reader() {
    let wrap = |inner: &str| {
        format!(
            "<D:propertyupdate xmlns:D=\"DAV:\"><D:set><D:prop><D:displayname>{inner}</D:displayname></D:prop></D:set></D:propertyupdate>"
        )
    };
    assert_eq!(read_body(wrap("a&#1;b").as_bytes(), LIMITS), Err(refusal("dav_xml_invalid")));
    assert_eq!(read_body(wrap("a\u{1}b").as_bytes(), LIMITS), Err(refusal("dav_xml_invalid")));
    assert_eq!(read_body(wrap("a&#xFFFE;b").as_bytes(), LIMITS), Err(refusal("dav_xml_invalid")));
    let Ok(Some(RequestBody::Proppatch(ops))) = read_body(wrap("a&#9;b").as_bytes(), LIMITS) else {
        panic!("a tab is a legal character");
    };
    assert_eq!(ops, vec![PatchOp::Set(name(NS_DAV, "displayname"), xml_value("a\tb"))]);
}

#[tokio::test]
async fn illegal_characters_are_replaced_by_the_writer() {
    let multistatus = Multistatus {
        responses: vec![MsResponse::Props {
            href: "/a\u{1}b".to_string(),
            propstats: vec![PropStat {
                status: 200,
                props: vec![
                    (name(NS_DAV, "displayname"), PropValue::Text("x\u{2}y\u{FFFE}z".to_string())),
                    (name("urn:example:x", "p"), PropValue::Dead(XmlValue { xml: String::new(), lang: Some("e\u{3}n".to_string()) })),
                ],
                error: None,
            }],
        }],
        sync_token: Some("t\u{4}".to_string()),
    };
    let body = String::from_utf8(multistatus.to_bytes()).unwrap_or_default();
    assert!(body.contains("<D:href>/a\u{FFFD}b</D:href>"), "{body}");
    assert!(body.contains("<D:displayname>x\u{FFFD}y\u{FFFD}z</D:displayname>"), "{body}");
    assert!(body.contains("xml:lang=\"e\u{FFFD}n\""), "{body}");
    assert!(body.contains("<D:sync-token>t\u{FFFD}</D:sync-token>"), "{body}");

    let failed = DavError::HookFailed { error_id: "e\u{1}1".to_string() }.into_response();
    assert!(text(failed).await.contains("<F:error-id>e\u{FFFD}1</F:error-id>"));
}

#[tokio::test]
async fn a_hook_refusal_has_its_status_and_the_privilege_element() {
    let head = "<?xml version=\"1.0\" encoding=\"utf-8\"?><D:error xmlns:D=\"DAV:\" xmlns:F=\"urn:ferrobase:dav\">";
    let forbidden = DavError::HookRefused { status: 403, reason: "no <way>".to_string() }.into_response();
    assert_eq!(forbidden.status().as_u16(), 403);
    assert_eq!(
        text(forbidden).await,
        format!("{head}<D:need-privileges/><F:code>dav_hook_refused</F:code><F:reason>no &lt;way&gt;</F:reason></D:error>")
    );
    for status in [409_u16, 507] {
        let refused = DavError::HookRefused { status, reason: "over quota".to_string() }.into_response();
        assert_eq!(refused.status().as_u16(), status);
        assert_eq!(text(refused).await, format!("{head}<F:code>dav_hook_refused</F:code><F:reason>over quota</F:reason></D:error>"));
    }
    // A hook can name any status; only 403, 409 and 507 are the answers of a refusal.
    let other = DavError::HookRefused { status: 418, reason: "tea".to_string() }.into_response();
    assert_eq!(other.status().as_u16(), 500);
}
