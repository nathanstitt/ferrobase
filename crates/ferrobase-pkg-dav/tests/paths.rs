//! S11 (plan dav-2, Task 6): the paths of spec 10.1 parse into their resources, with each segment percent-decoded, and
//! `Href::of` gives each path back. A segment that is empty, `.` or `..`, or that holds `/` or NUL after the decode, makes
//! the path no DAV path.

use ferrobase_pkg_dav::path::{DavPath, Href, Root, parse};

const ANN: &str = "01JANN0000000000000000000A";
const ROW: &str = "01JROW0000000000000000000B";

fn roots() -> Vec<String> {
    vec!["/dav".to_string(), "/drive".to_string()]
}

fn s(text: &str) -> String {
    text.to_string()
}

/// Each variant of `DavPath`, from its path: the root and the parsed value.
fn fixtures() -> Vec<(String, &'static str, DavPath)> {
    vec![
        (s("/dav/"), "/dav", DavPath::Context),
        (format!("/dav/principals/{ANN}/"), "/dav", DavPath::Principal { user: s(ANN) }),
        (format!("/dav/cal/{ANN}/"), "/dav", DavPath::CalHome { user: s(ANN) }),
        (format!("/dav/card/{ANN}/"), "/dav", DavPath::CardHome { user: s(ANN) }),
        (format!("/dav/files/{ANN}/"), "/dav", DavPath::FileHome { user: s(ANN) }),
        (format!("/dav/cal/{ANN}/work/{ROW}/"), "/dav", DavPath::Calendar { user: s(ANN), entry: s("work"), parent: s(ROW) }),
        (
            format!("/dav/cal/{ANN}/work/{ROW}/a%20b.ics"),
            "/dav",
            DavPath::CalObject { user: s(ANN), entry: s("work"), parent: s(ROW), href: s("a b.ics") },
        ),
        (format!("/dav/cal/{ANN}/inbox/"), "/dav", DavPath::Inbox { user: s(ANN) }),
        (format!("/dav/cal/{ANN}/inbox/x.ics"), "/dav", DavPath::InboxItem { user: s(ANN), name: s("x.ics") }),
        (format!("/dav/cal/{ANN}/outbox/"), "/dav", DavPath::Outbox { user: s(ANN) }),
        (format!("/dav/card/{ANN}/people/{ROW}/"), "/dav", DavPath::Book { user: s(ANN), entry: s("people"), parent: s(ROW) }),
        (
            format!("/dav/card/{ANN}/people/{ROW}/c.vcf"),
            "/dav",
            DavPath::Card { user: s(ANN), entry: s("people"), parent: s(ROW), href: s("c.vcf") },
        ),
        (format!("/dav/files/{ANN}/drive/"), "/dav", DavPath::Files { user: s(ANN), entry: s("drive"), names: vec![] }),
        (
            format!("/dav/files/{ANN}/drive/My%20Files/a%20b%20(1).txt"),
            "/dav",
            DavPath::Files { user: s(ANN), entry: s("drive"), names: vec![s("My Files"), s("a b (1).txt")] },
        ),
        (
            format!("/drive/files/{ANN}/drive/Shared/"),
            "/drive",
            DavPath::Files { user: s(ANN), entry: s("drive"), names: vec![s("Shared")] },
        ),
        (s("/drive/"), "/drive", DavPath::Context),
    ]
}

#[test]
fn paths_parse_and_hrefs_round_trip() {
    let list = fixtures();
    assert!(!list.is_empty());
    for (path, root, expected) in &list {
        let parsed = parse(path, &roots());
        assert_eq!(parsed, Some((Root((*root).to_string()), expected.clone())), "{path}");
        // A folder path ends with `/`: `Href::collection` gives it back; a file path has no `/` at the end.
        let href = if path.ends_with('/') {
            Href::collection(&Root((*root).to_string()), expected)
        } else {
            Href::of(&Root((*root).to_string()), expected)
        };
        assert_eq!(&href, path, "the href of {expected:?}");
    }
}

/// The same path with no `/` at the end parses to the same value.
#[test]
fn a_trailing_slash_is_the_same_path() {
    assert_eq!(parse("/dav", &roots()), Some((Root(s("/dav")), DavPath::Context)));
    assert_eq!(
        parse(&format!("/dav/files/{ANN}/drive"), &roots()),
        Some((Root(s("/dav")), DavPath::Files { user: s(ANN), entry: s("drive"), names: vec![] }))
    );
    assert_eq!(parse(&format!("/dav/principals/{ANN}"), &roots()), Some((Root(s("/dav")), DavPath::Principal { user: s(ANN) })));
}

/// A collection href ends with `/`, and a segment with a space, `%` or a `#` is percent-encoded.
#[test]
fn hrefs_are_percent_encoded() {
    let root = Root(s("/dav"));
    let path = DavPath::Files { user: s(ANN), entry: s("drive"), names: vec![s("50% #1")] };
    assert_eq!(Href::of(&root, &path), format!("/dav/files/{ANN}/drive/50%25%20%231"));
    assert_eq!(Href::collection(&root, &path), format!("/dav/files/{ANN}/drive/50%25%20%231/"));
    assert_eq!(Href::of(&root, &DavPath::Principal { user: s(ANN) }), format!("/dav/principals/{ANN}/"));
}

/// `..`, `.`, an empty segment, an encoded `/` and a NUL are no DAV path; so is a path of no root and an unknown kind.
#[test]
fn bad_segments_are_refused() {
    let refused = [
        format!("/dav/files/{ANN}/drive/../x"),
        format!("/dav/files/{ANN}/drive/%2e%2e/x"),
        format!("/dav/files/{ANN}/drive/./x"),
        format!("/dav/files/{ANN}/drive//x"),
        format!("/dav/files/{ANN}/drive/a%2fb"),
        format!("/dav/files/{ANN}/drive/a%00b"),
        format!("/dav/files/{ANN}/drive/%ff"),
        s("/dav/files//drive/"),
        format!("/other/files/{ANN}/drive/"),
        format!("/davx/files/{ANN}/drive/"),
        format!("/dav/mail/{ANN}/"),
        format!("/dav/principals/{ANN}/x"),
        format!("/dav/cal/{ANN}/work/"),
        format!("/dav/cal/{ANN}/work/{ROW}/a/b"),
        format!("/dav/cal/{ANN}/inbox/a/b"),
        format!("/dav/cal/{ANN}/outbox/{ROW}/"),
        s("/dav//"),
    ];
    for path in refused {
        assert_eq!(parse(&path, &roots()), None, "{path}");
    }
    // The twin: the same paths with good segments parse.
    assert!(parse(&format!("/dav/files/{ANN}/drive/a.b/x"), &roots()).is_some());
    assert!(parse(&format!("/dav/files/{ANN}/drive/..a/x"), &roots()).is_some());
}
