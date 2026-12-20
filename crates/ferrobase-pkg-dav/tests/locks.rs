//! The lock table and the `If` header (plan dav-2, Task 10, L1-L4; spec 13.4; RFC 4918 sections 6, 7, 9.10 and 10.4;
//! plan ruling 14). The times come from a `TestClock`: a lock expires only when the test moves the clock.

use std::time::Duration;

use ferrobase_data::{Clock, TestClock};
use ferrobase_pkg_dav::DavError;
use ferrobase_pkg_dav::if_header::{Condition, IfHeader, Test, parse_if};
use ferrobase_pkg_dav::locks::{Lock, LockDepth, LockRequest, LockScope, LockTable, LockTarget, WriteCheck, check_write};

const ANN: &str = "ann";
const BOB: &str = "bob";

/// A table with the default limits of the settings: 10,000 locks of at most 10 minutes.
fn table() -> LockTable {
    LockTable::new(10_000, Duration::from_secs(600))
}

fn at(path: &str) -> LockTarget {
    LockTarget::at(path)
}

fn request(path: &str, user: &str, scope: LockScope, depth: LockDepth) -> LockRequest {
    LockRequest { target: at(path), user: user.to_string(), scope, depth, owner: None, timeout: Some(Duration::from_secs(60)) }
}

/// The status and the code (or the precondition) of a refusal.
fn refusal(error: &DavError) -> (u16, String) {
    match error {
        DavError::Status { status, precondition, code } => {
            (*status, precondition.as_ref().map_or_else(|| (*code).to_string(), |precondition| precondition.local.to_string()))
        }
        other => panic!("not a plain refusal: {other:?}"),
    }
}

fn tokens(locks: &[Lock]) -> Vec<String> {
    let mut tokens: Vec<String> = locks.iter().map(|lock| lock.token.clone()).collect();
    tokens.sort();
    tokens
}

/// L1 (RFC 4918 section 6.2): two shared locks on one path pass; an exclusive one then is 423 `no-conflicting-lock`. An
/// exclusive lock of depth infinity on a folder blocks a lock of a child; with depth 0 it does not. A lock below a folder
/// blocks a lock of depth infinity on the folder. The row of a lock binds the same row at another path (a share root of
/// another user).
#[test]
fn exclusive_and_shared() {
    let clock = TestClock::at(1_000_000);
    let table = table();
    let first = table.lock(clock.now_ms(), request("/files/ann/drive/a.txt", ANN, LockScope::Shared, LockDepth::Zero)).unwrap();
    let second = table.lock(clock.now_ms(), request("/files/ann/drive/a.txt", BOB, LockScope::Shared, LockDepth::Zero)).unwrap();
    assert_ne!(first.token, second.token);
    for token in [&first.token, &second.token] {
        let uuid = token.strip_prefix("urn:uuid:").expect("a token is a urn:uuid");
        assert_eq!(uuid.len(), 36, "{token}");
        assert_eq!(uuid.as_bytes()[14], b'4', "a version 4 uuid: {token}");
        assert!(matches!(uuid.as_bytes()[19], b'8' | b'9' | b'a' | b'b'), "the variant of RFC 9562: {token}");
    }
    let exclusive = table.lock(clock.now_ms(), request("/files/ann/drive/a.txt", ANN, LockScope::Exclusive, LockDepth::Zero));
    assert_eq!(refusal(&exclusive.unwrap_err()), (423, "no-conflicting-lock".to_string()));

    let folder = table.lock(clock.now_ms(), request("/files/ann/drive/Docs", ANN, LockScope::Exclusive, LockDepth::Infinity)).unwrap();
    let child = table.lock(clock.now_ms(), request("/files/ann/drive/Docs/b.txt", ANN, LockScope::Shared, LockDepth::Zero));
    assert_eq!(refusal(&child.unwrap_err()), (423, "no-conflicting-lock".to_string()));
    let beside = table.lock(clock.now_ms(), request("/files/ann/drive/Docs2/b.txt", ANN, LockScope::Exclusive, LockDepth::Zero));
    assert!(beside.is_ok(), "a name that starts with the folder name is not below it: {beside:?}");
    let on_child = table.locks_on(clock.now_ms(), &at("/files/ann/drive/Docs/b.txt"));
    assert_eq!(tokens(&on_child), vec![folder.token.clone()], "the lock of the folder covers the child");

    table.lock(clock.now_ms(), request("/files/ann/drive/Flat", ANN, LockScope::Exclusive, LockDepth::Zero)).unwrap();
    let flat_child = table.lock(clock.now_ms(), request("/files/ann/drive/Flat/c.txt", ANN, LockScope::Exclusive, LockDepth::Zero));
    assert!(flat_child.is_ok(), "a lock of depth 0 does not cover a child: {flat_child:?}");
    let over = table.lock(clock.now_ms(), request("/files/ann/drive/Flat", BOB, LockScope::Exclusive, LockDepth::Infinity));
    assert_eq!(refusal(&over.unwrap_err()), (423, "no-conflicting-lock".to_string()));
    table.lock(clock.now_ms(), request("/files/ann/drive/Up/deep/d.txt", ANN, LockScope::Exclusive, LockDepth::Zero)).unwrap();
    let above = table.lock(clock.now_ms(), request("/files/ann/drive/Up", ANN, LockScope::Shared, LockDepth::Infinity));
    assert_eq!(refusal(&above.unwrap_err()), (423, "no-conflicting-lock".to_string()), "a lock below a folder blocks it");

    let with_row = |path: &str, user: &str| LockRequest {
        target: LockTarget::at(path).with_row("drive:01ROW"),
        ..request(path, user, LockScope::Exclusive, LockDepth::Zero)
    };
    table.lock(clock.now_ms(), with_row("/files/ann/drive/Documents/Shared/e.txt", ANN)).unwrap();
    let other_path = table.lock(clock.now_ms(), with_row("/files/bob/drive/Shared/e.txt", BOB));
    assert_eq!(refusal(&other_path.unwrap_err()), (423, "no-conflicting-lock".to_string()), "one row at two paths");
}

/// L2 (spec 13.4): a request of `Infinite` gets `lockMaxDuration` (600 s), and so does one of more; a shorter one keeps
/// its time. After the clock moves 601 s `locks_on` is empty. A refresh restarts the time; a refresh of another user, or
/// of a token that no lock has, is 412.
#[test]
fn timeouts_are_capped_and_expire() {
    let clock = TestClock::at(5_000_000);
    let table = table();
    let infinite = LockRequest { timeout: None, ..request("/files/ann/drive/a.txt", ANN, LockScope::Exclusive, LockDepth::Zero) };
    let lock = table.lock(clock.now_ms(), infinite).unwrap();
    assert_eq!(lock.expires_at, clock.now_ms() + 600_000, "Infinite gives the maximum");
    let long = LockRequest {
        timeout: Some(Duration::from_secs(4_000_000_000)),
        ..request("/files/ann/drive/b.txt", ANN, LockScope::Exclusive, LockDepth::Zero)
    };
    assert_eq!(table.lock(clock.now_ms(), long).unwrap().expires_at, clock.now_ms() + 600_000, "a longer time gets the maximum");
    let short = table.lock(clock.now_ms(), request("/files/ann/drive/c.txt", ANN, LockScope::Exclusive, LockDepth::Zero)).unwrap();
    assert_eq!(short.expires_at, clock.now_ms() + 60_000);

    clock.advance(Duration::from_secs(300));
    let refreshed = table.refresh(clock.now_ms(), &at("/files/ann/drive/a.txt"), ANN, &lock.token, None).unwrap();
    assert_eq!(refreshed.expires_at, clock.now_ms() + 600_000, "a refresh restarts the time");
    let other = table.refresh(clock.now_ms(), &at("/files/ann/drive/a.txt"), BOB, &lock.token, None);
    assert_eq!(refusal(&other.unwrap_err()).0, 412, "a refresh of another user's lock");
    let unknown = table.refresh(clock.now_ms(), &at("/files/ann/drive/a.txt"), ANN, "urn:uuid:no-lock", None);
    assert_eq!(refusal(&unknown.unwrap_err()).0, 412);

    clock.advance(Duration::from_secs(301));
    assert_eq!(tokens(&table.locks_on(clock.now_ms(), &at("/files/ann/drive/b.txt"))), Vec::<String>::new(), "601 s: gone");
    assert_eq!(tokens(&table.locks_on(clock.now_ms(), &at("/files/ann/drive/a.txt"))), vec![lock.token.clone()], "refreshed");
    clock.advance(Duration::from_secs(300));
    assert!(table.locks_on(clock.now_ms(), &at("/files/ann/drive/a.txt")).is_empty(), "601 s after the refresh");
    let again = table.lock(clock.now_ms(), request("/files/ann/drive/a.txt", BOB, LockScope::Exclusive, LockDepth::Zero));
    assert!(again.is_ok(), "an expired lock does not conflict: {again:?}");
}

/// L3 (spec 13.4): with a maximum of 3, a 4th lock is 503 `dav_locks_full`. An expired lock does not count, and an
/// UNLOCK gives its place back.
#[test]
fn the_table_has_a_bound() {
    let clock = TestClock::at(0);
    let table = LockTable::new(3, Duration::from_secs(600));
    let mut locks = Vec::new();
    for name in ["a", "b", "c"] {
        let path = format!("/files/ann/drive/{name}");
        locks.push(table.lock(clock.now_ms(), request(&path, ANN, LockScope::Exclusive, LockDepth::Zero)).unwrap());
    }
    let full = table.lock(clock.now_ms(), request("/files/ann/drive/d", ANN, LockScope::Exclusive, LockDepth::Zero));
    assert_eq!(refusal(&full.unwrap_err()), (503, "dav_locks_full".to_string()));
    table.unlock(clock.now_ms(), &at("/files/ann/drive/a"), ANN, &locks[0].token).unwrap();
    table.lock(clock.now_ms(), request("/files/ann/drive/d", ANN, LockScope::Exclusive, LockDepth::Zero)).unwrap();
    clock.advance(Duration::from_secs(61));
    let after = table.lock(clock.now_ms(), request("/files/ann/drive/e", ANN, LockScope::Exclusive, LockDepth::Zero));
    assert!(after.is_ok(), "expired locks give their places back: {after:?}");
}

/// RFC 4918 section 9.11: an UNLOCK names a lock whose scope holds the request path (409
/// `lock-token-matches-request-uri`), of the signed-in user (403); a child of a folder of depth infinity may unlock it.
#[test]
fn unlock_needs_the_path_and_the_user() {
    let table = table();
    let lock = table.lock(0, request("/files/ann/drive/Docs", ANN, LockScope::Exclusive, LockDepth::Infinity)).unwrap();
    let elsewhere = table.unlock(0, &at("/files/ann/drive/Other"), ANN, &lock.token);
    assert_eq!(refusal(&elsewhere.unwrap_err()), (409, "lock-token-matches-request-uri".to_string()));
    let unknown = table.unlock(0, &at("/files/ann/drive/Docs"), ANN, "urn:uuid:none");
    assert_eq!(refusal(&unknown.unwrap_err()), (409, "lock-token-matches-request-uri".to_string()));
    let other_user = table.unlock(0, &at("/files/ann/drive/Docs"), BOB, &lock.token);
    assert_eq!(refusal(&other_user.unwrap_err()).0, 403, "a lock token is bound to its user");
    table.unlock(0, &at("/files/ann/drive/Docs/a.txt"), ANN, &lock.token).unwrap();
    assert!(table.locks_on(0, &at("/files/ann/drive/Docs")).is_empty());
}

/// A MOVE or a DELETE drops the locks at the source and below it (RFC 4918 section 7.5: a lock does not move with its
/// resource); the locks at the target stay and bind the moved row.
#[test]
fn a_move_drops_the_locks_of_the_source() {
    let table = table();
    let source = table.lock(0, request("/files/ann/drive/Docs", ANN, LockScope::Exclusive, LockDepth::Infinity)).unwrap();
    let below = table.lock(0, request("/files/ann/drive/Docs2/x/y", ANN, LockScope::Exclusive, LockDepth::Zero)).unwrap();
    let target = table.lock(0, request("/files/ann/drive/New", ANN, LockScope::Exclusive, LockDepth::Zero)).unwrap();
    table.moved(&at("/files/ann/drive/Docs"), Some(&LockTarget::at("/files/ann/drive/New").with_row("drive:01MOVED")));
    assert!(table.locks_on(0, &at("/files/ann/drive/Docs")).is_empty());
    assert_eq!(tokens(&table.locks_on(0, &at("/files/ann/drive/Docs2/x/y"))), vec![below.token.clone()], "a name beside it");
    let moved_row = LockTarget::at("/files/bob/drive/Elsewhere").with_row("drive:01MOVED");
    assert_eq!(tokens(&table.locks_on(0, &moved_row)), vec![target.token.clone()], "the lock at the target binds the moved row");
    table.moved(&at("/files/ann/drive/Docs2"), None);
    assert!(table.locks_on(0, &at("/files/ann/drive/Docs2/x/y")).is_empty(), "a DELETE drops the locks below");
    assert_ne!(source.token, target.token);
}

/// Fix round 4, I6 (RFC 4918 section 7.5: a MOVE does not move a write lock with its resource; section 9.9: a MOVE is
/// a COPY, then a DELETE of the source): a MOVE of the folder M (chain [A, root]) to below N drops each lock whose root
/// is in the moved tree, by path (`A/M/y.txt`) and by a stored chain at another path (the row X at Carl's path). A lock
/// whose chain holds only A (beside M) stays. No lock then binds a deep write of N, and A is bound only by the lock
/// beside M.
#[test]
fn a_move_drops_the_locks_below_it() {
    let table = table();
    let chain = |keys: &[&str]| keys.iter().map(|key| (*key).to_string()).collect::<Vec<_>>();
    let by_chain =
        LockTarget::at("/files/carl/drive/M/x.txt").with_row("drive:X").with_ancestors(chain(&["drive:M", "drive:A", "drive:@ann"]));
    table.lock(0, LockRequest { target: by_chain, ..request("", "carl", LockScope::Exclusive, LockDepth::Zero) }).unwrap();
    let by_path =
        LockTarget::at("/files/ann/drive/A/M/y.txt").with_row("drive:Y").with_ancestors(chain(&["drive:M", "drive:A", "drive:@ann"]));
    table.lock(0, LockRequest { target: by_path, ..request("", ANN, LockScope::Exclusive, LockDepth::Zero) }).unwrap();
    let beside = LockTarget::at("/files/ann/drive/A/z.txt").with_row("drive:Z").with_ancestors(chain(&["drive:A", "drive:@ann"]));
    let beside = table.lock(0, LockRequest { target: beside, ..request("", ANN, LockScope::Exclusive, LockDepth::Zero) }).unwrap();
    let from = LockTarget::at("/files/ann/drive/A/M").with_row("drive:M").deep();
    let to = LockTarget::at("/files/ann/drive/N/M").with_row("drive:M").with_ancestors(chain(&["drive:N", "drive:@ann"]));
    table.moved(&from, Some(&to));
    assert!(table.locks_on(0, &at("/files/carl/drive/M/x.txt").with_row("drive:X")).is_empty(), "the lock by chain is dropped");
    assert!(table.locks_on(0, &at("/files/ann/drive/N/M/y.txt").with_row("drive:Y")).is_empty(), "the lock by path is dropped");
    let at_n = LockTarget::at("/files/ann/drive/N").with_row("drive:N").deep();
    assert_eq!(check_one(&table, ANN, &at_n, None), Ok(()), "no lock binds the new parent");
    let at_a = LockTarget::at("/files/ann/drive/A").with_row("drive:A").deep();
    assert_eq!(refusal(&check_one(&table, ANN, &at_a, None).unwrap_err()).0, 423, "the lock beside M stays");
    assert_eq!(tokens(&table.locks_on(0, &at("/files/ann/drive/A/z.txt"))), vec![beside.token]);
}

/// The examples of RFC 4918 section 10.4 (10.4.6 to 10.4.12) parse; a bad header is 400.
#[test]
fn if_header_forms() {
    let token = "urn:uuid:181d4fae-7d8c-11d0-a765-00a0c91e6bf2";
    let other = "urn:uuid:58f202ac-22cf-11d1-b12d-002035b29092";
    let state = |not: bool, token: &str| Condition { not, test: Test::Token(token.to_string()) };
    let etag = |not: bool, etag: &str| Condition { not, test: Test::Etag(etag.to_string()) };
    let cases: Vec<(String, IfHeader)> = vec![
        (
            format!("(<{token}> [\"I am an ETag\"]) ([\"I am another ETag\"])"),
            IfHeader {
                lists: vec![
                    (None, vec![state(false, token), etag(false, "\"I am an ETag\"")]),
                    (None, vec![etag(false, "\"I am another ETag\"")]),
                ],
            },
        ),
        (format!("(Not <{token}> <{other}>)"), IfHeader { lists: vec![(None, vec![state(true, token), state(false, other)])] }),
        (
            format!("(<{token}>) (Not <DAV:no-lock>)"),
            IfHeader { lists: vec![(None, vec![state(false, token)]), (None, vec![state(true, "DAV:no-lock")])] },
        ),
        (
            format!("<http://www.example.com/resource1> (<{token}> [W/\"A weak ETag\"]) ([\"strong ETag\"])"),
            IfHeader {
                lists: vec![
                    (Some("http://www.example.com/resource1".to_string()), vec![state(false, token), etag(false, "W/\"A weak ETag\"")]),
                    (Some("http://www.example.com/resource1".to_string()), vec![etag(false, "\"strong ETag\"")]),
                ],
            },
        ),
        (
            format!("<http://www.example.com/specs/> (<{token}>)"),
            IfHeader { lists: vec![(Some("http://www.example.com/specs/".to_string()), vec![state(false, token)])] },
        ),
        (
            "</specs/rfc2518.doc> ([\"4217\"])".to_string(),
            IfHeader { lists: vec![(Some("/specs/rfc2518.doc".to_string()), vec![etag(false, "\"4217\"")])] },
        ),
        (
            "</specs/rfc2518.doc> (Not [\"4217\"])".to_string(),
            IfHeader { lists: vec![(Some("/specs/rfc2518.doc".to_string()), vec![etag(true, "\"4217\"")])] },
        ),
        (
            format!("</a> (<{token}>) </b> (<{other}>) (not <DAV:no-lock>)"),
            IfHeader {
                lists: vec![
                    (Some("/a".to_string()), vec![state(false, token)]),
                    (Some("/b".to_string()), vec![state(false, other)]),
                    (Some("/b".to_string()), vec![state(true, "DAV:no-lock")]),
                ],
            },
        ),
        // Fix round 1, M4: an entity tag may hold `]` (RFC 7232 `etagc`); `Not` may end a line.
        ("([\"a]b\"])".to_string(), IfHeader { lists: vec![(None, vec![etag(false, "\"a]b\"")])] }),
        ("([ W/\"w\" ])".to_string(), IfHeader { lists: vec![(None, vec![etag(false, "W/\"w\"")])] }),
        (format!("(Not\r\n <{token}>)"), IfHeader { lists: vec![(None, vec![state(true, token)])] }),
    ];
    for (text, want) in cases {
        assert_eq!(parse_if(&text), Ok(want), "{text}");
    }
    for bad in [
        "([ ])",
        "([])",
        "([abc])",
        "([\"abc\" x])",
        "([W/abc])",
        "",
        "   ",
        "()",
        "(",
        "<urn:x>",
        "(<urn:x>",
        "(urn:x)",
        "(Not)",
        "(Nott <urn:x>)",
        "([\"open)",
        "</a>",
        "(<urn:x>) </a> (<urn:y>)",
        "</a> (<urn:x>) (<urn:y>) x",
        "(<>)",
    ] {
        let refused = parse_if(bad).expect_err(bad);
        assert_eq!(refusal(&refused).0, 400, "{bad}");
    }
}

/// The parts of one `check_write` of the tests: the request path is the one target, with the root `/dav`.
struct Write<'a> {
    table: &'a LockTable,
    user: &'a str,
    path: &'a str,
    etag: Option<&'a str>,
}

impl Write<'_> {
    fn check(&self, header: Option<&str>) -> Result<(), DavError> {
        let parsed = header.map(|text| parse_if(text).unwrap());
        let request = LockTarget::at(self.path);
        let tag_path = |tag: &str| tag.strip_prefix("/dav").map(|path| path.trim_end_matches('/').to_string());
        let etag_of = |path: &str| (path == self.path).then(|| self.etag.map(str::to_string)).flatten();
        let check = WriteCheck {
            user: self.user,
            root: "/dav",
            request: &request,
            targets: std::slice::from_ref(&request),
            header: parsed.as_ref(),
            tag_path: &tag_path,
            etag_of: &etag_of,
        };
        check_write(self.table, 0, &check)
    }
}

/// L4 (spec 13.4; RFC 4918 sections 7.5 and 10.4): `check_write` passes with the token and is 423
/// `lock-token-submitted` without it, with the href of the lock root. A header that names a token of no lock (and has no
/// other true list) is 412. `Not` inverts a condition; an entity tag is checked against the ETag of the resource; a
/// tagged list for the resource is judged on it. The token of another user's lock does not unlock the write.
#[test]
fn check_write_follows_the_if_header() {
    let table = table();
    let path = "/files/ann/drive/a.txt";
    let lock = table.lock(0, request(path, ANN, LockScope::Exclusive, LockDepth::Zero)).unwrap();
    let ann = Write { table: &table, user: ANN, path, etag: Some("\"e1\"") };
    let token = &lock.token;

    assert_eq!(ann.check(Some(&format!("(<{token}>)"))), Ok(()));
    let missing = ann.check(None).unwrap_err();
    assert_eq!(refusal(&missing), (423, "lock-token-submitted".to_string()));
    let DavError::Status { precondition: Some(precondition), .. } = &missing else { panic!("{missing:?}") };
    assert_eq!(precondition.hrefs, vec![format!("/dav{path}")], "the href of the lock root");
    assert_eq!(refusal(&ann.check(Some("(<urn:uuid:00000000-0000-4000-8000-000000000000>)")).unwrap_err()).0, 412);
    assert_eq!(
        refusal(&ann.check(Some("(<urn:uuid:00000000-0000-4000-8000-000000000000>) (Not <DAV:no-lock>)")).unwrap_err()),
        (423, "lock-token-submitted".to_string()),
        "a true header with no token of the lock"
    );
    assert_eq!(ann.check(Some(&format!("(<{token}>) (Not <DAV:no-lock>)"))), Ok(()));
    assert_eq!(refusal(&ann.check(Some(&format!("(Not <{token}>)"))).unwrap_err()).0, 412, "Not inverts the token");
    assert_eq!(ann.check(Some(&format!("(<{token}> [\"e1\"])"))), Ok(()));
    assert_eq!(refusal(&ann.check(Some(&format!("(<{token}> [\"e2\"])"))).unwrap_err()).0, 412, "the ETag differs");
    assert_eq!(refusal(&ann.check(Some(&format!("(<{token}> [W/\"e1\"])"))).unwrap_err()).0, 412, "a weak tag never matches");
    assert_eq!(ann.check(Some(&format!("(<{token}> [\"e2\"]) (<{token}> [\"e1\"])"))), Ok(()), "one true list is enough");
    assert_eq!(ann.check(Some(&format!("(<{token}> Not [\"e2\"])"))), Ok(()), "Not inverts the ETag");
    assert_eq!(ann.check(Some(&format!("</dav{path}> (<{token}>)"))), Ok(()), "a tagged list of the resource");
    assert_eq!(refusal(&ann.check(Some(&format!("</dav{path}> ([\"e2\"])"))).unwrap_err()).0, 412, "a false tagged list");

    let unlocked = Write { table: &table, user: ANN, path: "/files/ann/drive/b.txt", etag: Some("\"e1\"") };
    assert_eq!(unlocked.check(None), Ok(()), "no lock, no header");
    assert_eq!(unlocked.check(Some("([\"e1\"])")), Ok(()));
    assert_eq!(refusal(&unlocked.check(Some("([\"e2\"])")).unwrap_err()).0, 412, "an ETag condition also binds an unlocked path");
    assert_eq!(unlocked.check(Some(&format!("(Not <{token}>)"))), Ok(()), "the token does not cover b.txt");

    let bob = Write { table: &table, user: BOB, path, etag: Some("\"e1\"") };
    assert_eq!(refusal(&bob.check(Some(&format!("(<{token}>)"))).unwrap_err()), (423, "lock-token-submitted".to_string()));
    let DavError::Status { precondition: Some(precondition), .. } = bob.check(None).unwrap_err() else { panic!() };
    assert_eq!(precondition.hrefs, vec![format!("/dav{path}")], "another user's lock names only the path of the request");

    let folder = table.lock(0, request("/files/ann/drive/Docs", ANN, LockScope::Shared, LockDepth::Infinity)).unwrap();
    let child = Write { table: &table, user: ANN, path: "/files/ann/drive/Docs/new.txt", etag: None };
    assert_eq!(refusal(&child.check(None).unwrap_err()), (423, "lock-token-submitted".to_string()), "the folder's lock");
    let DavError::Status { precondition: Some(precondition), .. } = child.check(None).unwrap_err() else { panic!() };
    assert_eq!(precondition.hrefs, vec!["/dav/files/ann/drive/Docs".to_string()], "the href of the lock root");
    assert_eq!(child.check(Some(&format!("(<{}>)", folder.token))), Ok(()));
    assert_eq!(
        child.check(Some(&format!("</dav/files/ann/drive/Docs> (<{}>)", folder.token))),
        Ok(()),
        "a token in a list tagged with the folder is submitted"
    );
}

/// A deep target (a DELETE or a MOVE of a folder) needs the token of each lock below it.
#[test]
fn a_deep_write_needs_the_locks_below() {
    let table = table();
    let lock = table.lock(0, request("/files/ann/drive/Docs/a.txt", ANN, LockScope::Exclusive, LockDepth::Zero)).unwrap();
    let request = LockTarget::at("/files/ann/drive/Docs").deep();
    let none = |_: &str| None;
    let check = |header: Option<&IfHeader>| {
        check_write(
            &table,
            0,
            &WriteCheck {
                user: ANN,
                root: "/dav",
                request: &request,
                targets: std::slice::from_ref(&request),
                header,
                tag_path: &none,
                etag_of: &none,
            },
        )
    };
    assert_eq!(refusal(&check(None).unwrap_err()), (423, "lock-token-submitted".to_string()));
    let header = parse_if(&format!("</dav/files/ann/drive/Docs/a.txt> (<{}>)", lock.token)).unwrap();
    assert_eq!(check(Some(&header)), Ok(()), "a token of a list that the server cannot place still counts as submitted");
    // Fix round 1, M2: an untagged list is judged on the request URI itself (RFC 4918 section 10.4): the lock below the
    // folder is not a lock of the folder.
    let header = parse_if(&format!("(<{}>)", lock.token)).unwrap();
    assert_eq!(refusal(&check(Some(&header)).unwrap_err()).0, 412, "the token of a lock below is not the folder's");
}

/// The lock check of `user` on the one target `target` (also the request URI) with the `If` header `header`.
fn check_one(table: &LockTable, user: &str, target: &LockTarget, header: Option<&str>) -> Result<(), DavError> {
    let parsed = header.map(|text| parse_if(text).unwrap());
    let none = |_: &str| None;
    let check = WriteCheck {
        user,
        root: "/dav",
        request: target,
        targets: std::slice::from_ref(target),
        header: parsed.as_ref(),
        tag_path: &none,
        etag_of: &none,
    };
    check_write(table, 0, &check)
}

/// Fix round 1, I1 (RFC 4918 sections 6 and 7: a lock is on the resource at each URL): Ann's lock of depth infinity on
/// `Documents` (row DOC) binds Carl's path to `a.txt` below his share root (ancestors SH, DOC). His write is 423 with
/// his own href, and his exclusive LOCK there is 423. A depth-0 lock on DOC does not bind the row below it. Carl's lock
/// on `b.txt` at his path stores the chain of the rows above it (fix round 3, N4), so it binds Ann's deep write of
/// `Documents` with no read, conflicts with her LOCK of depth infinity there, and goes with her DELETE. A deep write of
/// another folder does not see it.
#[test]
fn a_lock_binds_the_rows_below_it_at_each_path() {
    let table = table();
    let documents = LockTarget::at("/files/ann/drive/Documents").with_row("drive:DOC");
    let ann_lock = LockRequest { target: documents.clone(), ..request("", ANN, LockScope::Exclusive, LockDepth::Infinity) };
    let ann_lock = table.lock(0, ann_lock).unwrap();
    let carl_a = LockTarget::at("/files/carl/drive/Shared/a.txt")
        .with_row("drive:A")
        .with_ancestors(vec!["drive:SH".to_string(), "drive:DOC".to_string()]);
    assert_eq!(tokens(&table.locks_on(0, &carl_a)), vec![ann_lock.token.clone()], "Ann's lock covers the row below");
    let refused = check_one(&table, "carl", &carl_a, None).unwrap_err();
    assert_eq!(refusal(&refused), (423, "lock-token-submitted".to_string()));
    let DavError::Status { precondition: Some(precondition), .. } = &refused else { panic!("{refused:?}") };
    assert_eq!(precondition.hrefs, vec!["/dav/files/carl/drive/Shared/a.txt".to_string()], "no path of Ann");
    let carl_lock = LockRequest { target: carl_a.clone(), ..request("", "carl", LockScope::Exclusive, LockDepth::Zero) };
    assert_eq!(refusal(&table.lock(0, carl_lock).unwrap_err()), (423, "no-conflicting-lock".to_string()));
    table.unlock(0, &documents, ANN, &ann_lock.token).unwrap();

    let flat = LockRequest { target: documents.clone(), ..request("", ANN, LockScope::Exclusive, LockDepth::Zero) };
    let flat = table.lock(0, flat).unwrap();
    assert!(table.locks_on(0, &carl_a).is_empty(), "a depth-0 lock does not cover the row below");
    table.unlock(0, &documents, ANN, &flat.token).unwrap();

    let carl_b = LockTarget::at("/files/carl/drive/Shared/b.txt").with_row("drive:B").with_ancestors(vec![
        "drive:SH".to_string(),
        "drive:DOC".to_string(),
        "drive:@ann".to_string(),
    ]);
    let carl_b = LockRequest { target: carl_b, ..request("", "carl", LockScope::Exclusive, LockDepth::Zero) };
    let carl_b = table.lock(0, carl_b).unwrap();
    assert_eq!(carl_b.chain, vec!["drive:SH".to_string(), "drive:DOC".to_string(), "drive:@ann".to_string()]);
    let deep = documents.clone().deep();
    assert_eq!(refusal(&check_one(&table, ANN, &deep, None).unwrap_err()), (423, "lock-token-submitted".to_string()));
    let other = LockTarget::at("/files/ann/drive/Other").with_row("drive:OTHER").deep();
    assert_eq!(check_one(&table, ANN, &other, None), Ok(()), "a folder that the lock's chain does not hold");
    let root = LockTarget::at("/files/ann/drive").with_row("drive:@ann").deep();
    assert_eq!(refusal(&check_one(&table, ANN, &root, None).unwrap_err()).0, 423, "the root of Ann holds the chain");
    let over = LockRequest { target: deep.clone(), ..request("", ANN, LockScope::Shared, LockDepth::Infinity) };
    assert_eq!(refusal(&table.lock(0, over).unwrap_err()), (423, "no-conflicting-lock".to_string()));
    table.moved(&deep, None);
    let at_b = LockTarget::at("/files/carl/drive/Shared/b.txt").with_row("drive:B");
    assert!(table.locks_on(0, &at_b).is_empty(), "the DELETE of Documents drops the lock below it: {}", carl_b.token);
}

/// Fix round 1, I2 (RFC 4918 section 6.2): a shared lock is a write permit that many hold together. With shared locks
/// of Ann and Bob on one file, each writes with the token of a lock of their own; with no token each write is 423, and a
/// token of the other user does not count. Two shared locks of one user: one token is enough.
#[test]
fn one_token_of_a_shared_lock_is_enough() {
    let table = table();
    let path = "/files/ann/drive/x.txt";
    let ann = table.lock(0, request(path, ANN, LockScope::Shared, LockDepth::Zero)).unwrap();
    let bob = table.lock(0, request(path, BOB, LockScope::Shared, LockDepth::Zero)).unwrap();
    let target = at(path);
    assert_eq!(check_one(&table, ANN, &target, Some(&format!("(<{}>)", ann.token))), Ok(()));
    assert_eq!(check_one(&table, BOB, &target, Some(&format!("(<{}>)", bob.token))), Ok(()));
    assert_eq!(refusal(&check_one(&table, ANN, &target, None).unwrap_err()).0, 423);
    assert_eq!(refusal(&check_one(&table, ANN, &target, Some(&format!("(<{}>)", bob.token))).unwrap_err()).0, 423);
    let again = table.lock(0, request(path, ANN, LockScope::Shared, LockDepth::Zero)).unwrap();
    assert_eq!(check_one(&table, ANN, &target, Some(&format!("(<{}>)", again.token))), Ok(()), "one of two own locks");
}

/// Fix round 1, I4: with at most 10 locks and 2 for each user, Ann's 3rd lock is 503 `dav_user_locks_full` (also for
/// `can_lock`, the check before the row of a new name); Bob's first lock passes. An UNLOCK, and the end of a time, give
/// Ann a place again.
#[test]
fn each_user_has_a_bound() {
    let clock = TestClock::at(0);
    let table = LockTable::new(10, Duration::from_secs(600)).with_per_user(2);
    let first = table.lock(clock.now_ms(), request("/files/ann/drive/a", ANN, LockScope::Exclusive, LockDepth::Zero)).unwrap();
    table.lock(clock.now_ms(), request("/files/ann/drive/b", ANN, LockScope::Exclusive, LockDepth::Zero)).unwrap();
    let third = request("/files/ann/drive/c", ANN, LockScope::Exclusive, LockDepth::Zero);
    assert_eq!(refusal(&table.can_lock(clock.now_ms(), &third).unwrap_err()), (503, "dav_user_locks_full".to_string()));
    assert_eq!(refusal(&table.lock(clock.now_ms(), third.clone()).unwrap_err()), (503, "dav_user_locks_full".to_string()));
    table.lock(clock.now_ms(), request("/files/bob/drive/a", BOB, LockScope::Exclusive, LockDepth::Zero)).unwrap();
    table.unlock(clock.now_ms(), &at("/files/ann/drive/a"), ANN, &first.token).unwrap();
    table.lock(clock.now_ms(), third).unwrap();
    clock.advance(Duration::from_secs(61));
    let after = table.lock(clock.now_ms(), request("/files/ann/drive/d", ANN, LockScope::Exclusive, LockDepth::Zero));
    assert!(after.is_ok(), "expired locks give their places back: {after:?}");
}
