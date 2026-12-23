//! PROPFIND, PROPPATCH and OPTIONS of the DAV package, the per-user dead properties and the privileges from the rules
//! (plan dav-2, Task 7, P1-P7; DAV spec sections 12, 13.2, 13.5 and ruling 13; plan rulings 21 and 23).
//!
//! Test rules: no sleep, no poll, no time bound. Each wait is on a ready line, an answer or the end of a process. No
//! password and no `Authorization` header goes into a failure message: each assert names a status, a header of the
//! answer or a body of the answer.
#![cfg(unix)]
use crate::common;
use crate::dav_support;

use dav_support::{DavAnswer, DavApp, DavClient};
use sha2::Digest as _;

const ANN: &str = "ann@example.test";
const BOB: &str = "bob@example.test";

/// The status and the body of an answer, for a failure message.
fn shown(answer: &DavAnswer) -> String {
    format!("{} {}", answer.status, answer.xml())
}

/// A `PROPFIND` of `path` with `depth` (`None`: no header) and `body`.
fn propfind(client: &DavClient, path: &str, depth: Option<&str>, body: &str) -> DavAnswer {
    let mut headers = vec![("Content-Type", "application/xml")];
    if let Some(depth) = depth {
        headers.push(("Depth", depth));
    }
    client.send("PROPFIND", path, &headers, body.as_bytes())
}

/// A `PROPFIND` body that names `props` (inner XML of `D:prop`).
fn prop_body(props: &str) -> String {
    format!(r#"<?xml version="1.0" encoding="utf-8"?><D:propfind xmlns:D="DAV:"><D:prop>{props}</D:prop></D:propfind>"#)
}

/// A `PROPPATCH` of `path` with the inner XML `ops` of `D:propertyupdate` (each a `D:set` or a `D:remove`).
fn proppatch(client: &DavClient, path: &str, ops: &str) -> DavAnswer {
    let body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><D:propertyupdate xmlns:D="DAV:" xmlns:X="urn:x" xmlns:F="urn:ferrobase:dav">{ops}</D:propertyupdate>"#
    );
    client.send("PROPPATCH", path, &[("Content-Type", "application/xml")], body.as_bytes())
}

/// A `D:set` of the inner XML `props`.
fn set(props: &str) -> String {
    format!("<D:set><D:prop>{props}</D:prop></D:set>")
}

/// The hrefs of the responses of a multistatus: the first (the resource itself), then the members in text order (an
/// answer lists them in id order, which the seed does not fix).
fn hrefs(xml: &str) -> Vec<String> {
    let mut all: Vec<String> = xml
        .split("<D:response>")
        .skip(1)
        .filter_map(|part| part.strip_prefix("<D:href>")?.split("</D:href>").next())
        .map(str::to_string)
        .collect();
    if let Some(members) = all.get_mut(1..) {
        members.sort();
    }
    all
}

/// The status of the propstat that holds `element` (the start of a property element), or `None` when no propstat has it.
fn status_of(xml: &str, element: &str) -> Option<u16> {
    xml.split("<D:propstat>").skip(1).find(|part| part.contains(element)).and_then(|part| {
        let status = part.split("<D:status>HTTP/1.1 ").nth(1)?;
        status.get(..3)?.parse().ok()
    })
}

/// The propstat text that holds `element`.
fn propstat_of<'a>(xml: &'a str, element: &str) -> Option<&'a str> {
    xml.split("<D:propstat>").skip(1).find(|part| part.contains(element))
}

/// The privilege names of a `current-user-privilege-set` in `xml`, in order.
fn privileges(xml: &str) -> Vec<String> {
    let Some(set) =
        xml.split("<D:current-user-privilege-set>").nth(1).and_then(|rest| rest.split("</D:current-user-privilege-set>").next())
    else {
        return Vec::new();
    };
    set.split("<D:privilege><D:").skip(1).filter_map(|part| part.split("/>").next()).map(str::to_string).collect()
}

/// P1 (plan ruling 21): `Depth: infinity` and no `Depth` header are each 403 with `propfind-finite-depth`; `Depth: 0`
/// and `Depth: 1` are 207.
#[test]
fn depth_infinity_and_no_depth_are_refused() {
    let dav = DavApp::start();
    let client = dav.client(ANN);
    let folder = format!("/dav/files/{}/drive/Documents/", dav.seeded.ann);
    for depth in [Some("infinity"), Some("Infinity"), None] {
        let answer = propfind(&client, &folder, depth, "");
        assert_eq!(answer.status, 403, "{depth:?}: {}", shown(&answer));
        assert!(answer.xml().contains("<D:propfind-finite-depth/>"), "{depth:?}: {}", shown(&answer));
    }
    for depth in ["0", "1"] {
        let answer = propfind(&client, &folder, Some(depth), "");
        assert_eq!(answer.status, 207, "{depth}: {}", shown(&answer));
    }
    let answer = propfind(&client, &folder, Some("2"), "");
    assert_eq!(answer.status, 400, "a depth that is not 0, 1 or infinity: {}", shown(&answer));
}

/// P2 (spec 9.4): Bob's `Depth: 1` of his entry root lists `Bob files/` and `Shared/` (a shared root: Bob cannot read
/// `Documents`), not `Documents/`; Ann's lists `Documents/` and not `Shared/` (she reads its parent). The file home lists
/// the folder of the entry; `Depth: 1` of a folder lists its rows.
#[test]
fn the_file_home_lists_roots_and_shared_roots() {
    let dav = DavApp::start();
    let (ann, bob) = (&dav.seeded.ann, &dav.seeded.bob);
    let answer = propfind(&dav.client(BOB), &format!("/dav/files/{bob}/drive/"), Some("1"), "");
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    let root = format!("/dav/files/{bob}/drive/");
    assert_eq!(hrefs(&answer.xml()), [root.clone(), format!("{root}Bob%20files/"), format!("{root}Shared/")], "{}", shown(&answer));

    let answer = propfind(&dav.client(ANN), &format!("/dav/files/{ann}/drive/"), Some("1"), "");
    let root = format!("/dav/files/{ann}/drive/");
    assert_eq!(hrefs(&answer.xml()), [root.clone(), format!("{root}Documents/")], "{}", shown(&answer));

    let answer = propfind(&dav.client(ANN), &format!("/dav/files/{ann}/"), Some("1"), "");
    assert_eq!(hrefs(&answer.xml()), [format!("/dav/files/{ann}/"), root.clone()], "{}", shown(&answer));

    let answer = propfind(&dav.client(BOB), &format!("/dav/files/{bob}/drive/Shared/"), Some("1"), "");
    let shared = format!("/dav/files/{bob}/drive/Shared/");
    let want = [shared.clone(), format!("{shared}a.txt"), format!("{shared}b.txt"), format!("{shared}c.pdf")];
    assert_eq!(hrefs(&answer.xml()), want, "{}", shown(&answer));
}

/// P3: the live properties of `a.txt` (its size, the quoted SHA-256 of its bytes, its type, an empty resource type), the
/// `collection` type of a folder, the names of `propname`, and an unknown property as 404 in its own propstat.
#[test]
fn the_live_properties_of_a_file() {
    let dav = DavApp::start();
    let ann = &dav.seeded.ann;
    let bytes = std::fs::read(std::path::Path::new(common::EXAMPLE).join("packages/drive/seed-assets/a.txt")).unwrap();
    // The ETag is the first 32 hex characters of the SHA-256 (the ETag ruling of Task 10).
    let hash: String = sha2::Sha256::digest(&bytes).iter().take(16).map(|byte| format!("{byte:02x}")).collect();
    let client = dav.client(ANN);
    let file = format!("/dav/files/{ann}/drive/Documents/Shared/a.txt");
    let body = prop_body(
        "<D:getcontentlength/><D:getetag/><D:getcontenttype/><D:resourcetype/><D:displayname/><D:getlastmodified/>\
         <D:creationdate/><X:unknown xmlns:X=\"urn:x\"/>",
    );
    let answer = propfind(&client, &file, Some("0"), &body);
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    let xml = answer.xml();
    for element in [
        format!("<D:getcontentlength>{}</D:getcontentlength>", bytes.len()),
        format!("<D:getetag>&quot;{hash}&quot;</D:getetag>"),
        "<D:getcontenttype>text/plain</D:getcontenttype>".to_string(),
        "<D:resourcetype></D:resourcetype>".to_string(),
        "<D:displayname>a.txt</D:displayname>".to_string(),
    ] {
        assert!(xml.contains(&element), "{element}: {xml}");
        assert_eq!(status_of(&xml, &element), Some(200), "{element}: {xml}");
    }
    let modified = xml.split("<D:getlastmodified>").nth(1).and_then(|rest| rest.split("</D:getlastmodified>").next());
    assert!(modified.is_some_and(|text| text.ends_with(" GMT")), "an HTTP date: {xml}");
    assert!(xml.contains("<D:creationdate>"), "{xml}");
    assert_eq!(status_of(&xml, "<unknown xmlns=\"urn:x\"/>"), Some(404), "{xml}");
    assert!(!propstat_of(&xml, "<unknown").unwrap_or_default().contains("getetag"), "the unknown name has its own propstat: {xml}");

    let folder = format!("/dav/files/{ann}/drive/Documents/");
    let answer = propfind(&client, &folder, Some("0"), &prop_body("<D:resourcetype/><D:getcontentlength/>"));
    let xml = answer.xml();
    assert!(xml.contains("<D:resourcetype><D:collection/></D:resourcetype>"), "{xml}");
    assert_eq!(status_of(&xml, "<D:getcontentlength/>"), Some(404), "a folder has no size: {xml}");

    let names = r#"<?xml version="1.0" encoding="utf-8"?><D:propfind xmlns:D="DAV:"><D:propname/></D:propfind>"#;
    let answer = propfind(&client, &file, Some("0"), names);
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    let xml = answer.xml();
    for name in ["getcontentlength", "getetag", "getcontenttype", "resourcetype", "displayname", "current-user-privilege-set"] {
        assert!(xml.contains(&format!("<D:{name}/>")), "propname lists {name}: {xml}");
    }
    assert!(!xml.contains("text/plain"), "propname gives no value: {xml}");

    let answer = propfind(&client, &file, Some("0"), "");
    let xml = answer.xml();
    assert!(xml.contains("<D:getcontenttype>text/plain</D:getcontenttype>"), "an empty body is allprop: {xml}");
}

/// P4 (spec 13.5, spec ruling 13, plan ruling 23): Ann's dead property on `a.txt` is hers: she reads it back and Bob, who
/// reads the file, does not see it. 64 properties pass; a 65th is 507 `insufficient-storage` and the other op of that
/// request is 424, with nothing written; a value of 4097 bytes is 507 and one of 4096 passes. A name of the namespace
/// `urn:ferrobase:dav` is the server's: 403 `cannot-modify-protected-property`, and so is a live property.
#[test]
fn dead_properties_are_per_user_and_bounded() {
    let dav = DavApp::start();
    let (ann, bob) = (&dav.seeded.ann, &dav.seeded.bob);
    let (ann_client, bob_client) = (dav.client(ANN), dav.client(BOB));
    let file = format!("/dav/files/{ann}/drive/Documents/Shared/a.txt");
    let bobs_file = format!("/dav/files/{bob}/drive/Shared/a.txt");
    let color = prop_body("<X:color xmlns:X=\"urn:x\"/>");

    let answer = proppatch(&ann_client, &file, &set("<X:color>blue</X:color>"));
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    assert_eq!(status_of(&answer.xml(), "<color xmlns=\"urn:x\""), Some(200), "{}", shown(&answer));
    let answer = propfind(&ann_client, &file, Some("0"), &color);
    assert!(answer.xml().contains("<color xmlns=\"urn:x\">blue</color>"), "Ann reads her property: {}", shown(&answer));
    assert_eq!(status_of(&answer.xml(), "<color xmlns=\"urn:x\""), Some(200), "{}", shown(&answer));
    let answer = propfind(&bob_client, &bobs_file, Some("0"), &color);
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    assert_eq!(status_of(&answer.xml(), "<color xmlns=\"urn:x\""), Some(404), "Bob does not see it: {}", shown(&answer));
    assert!(!answer.xml().contains("blue"), "{}", shown(&answer));
    let answer = propfind(&bob_client, &bobs_file, Some("0"), "");
    assert!(!answer.xml().contains("color"), "Bob's allprop does not list it: {}", shown(&answer));

    // 63 more: 64 in all.
    let more: String = (1..64).map(|index| format!("<X:p{index}>v</X:p{index}>")).collect();
    let answer = proppatch(&ann_client, &file, &set(&more));
    assert_eq!(status_of(&answer.xml(), "<p63 xmlns=\"urn:x\""), Some(200), "the 64th passes: {}", shown(&answer));
    let answer = proppatch(&ann_client, &file, &set("<X:p64>v</X:p64><X:color>red</X:color>"));
    let xml = answer.xml();
    assert_eq!(status_of(&xml, "<p64 xmlns=\"urn:x\""), Some(507), "the 65th: {xml}");
    assert!(propstat_of(&xml, "<p64").is_some_and(|part| part.contains("<D:insufficient-storage/>")), "{xml}");
    assert_eq!(status_of(&xml, "<color xmlns=\"urn:x\""), Some(424), "the other op: {xml}");
    let answer = propfind(&ann_client, &file, Some("0"), &prop_body("<X:color xmlns:X=\"urn:x\"/><X:p64 xmlns:X=\"urn:x\"/>"));
    assert!(answer.xml().contains("<color xmlns=\"urn:x\">blue</color>"), "nothing was written: {}", shown(&answer));
    assert_eq!(status_of(&answer.xml(), "<p64 xmlns=\"urn:x\""), Some(404), "{}", shown(&answer));

    let long = |bytes: usize| set(&format!("<X:color>{}</X:color>", "a".repeat(bytes)));
    let answer = proppatch(&ann_client, &file, &long(4097));
    assert_eq!(status_of(&answer.xml(), "<color xmlns=\"urn:x\""), Some(507), "a value over 4 KiB: {}", shown(&answer));
    let answer = proppatch(&ann_client, &file, &long(4096));
    assert_eq!(status_of(&answer.xml(), "<color xmlns=\"urn:x\""), Some(200), "a value of 4 KiB: {}", shown(&answer));

    // Bob's own properties are counted apart from Ann's: his first one passes on the file that has Ann's 64.
    let answer = proppatch(&bob_client, &bobs_file, &set("<X:mine>b</X:mine>"));
    assert_eq!(status_of(&answer.xml(), "<mine xmlns=\"urn:x\""), Some(200), "{}", shown(&answer));

    for ops in
        [set("<F:segment>x</F:segment>"), "<D:remove><D:prop><F:segment/></D:prop></D:remove>".to_string(), set("<D:getetag>x</D:getetag>")]
    {
        let answer = proppatch(&ann_client, &file, &ops);
        let xml = answer.xml();
        let part = xml.split("<D:propstat>").nth(1).unwrap_or_default();
        assert!(part.contains("HTTP/1.1 403"), "{ops}: {xml}");
        assert!(part.contains("<D:cannot-modify-protected-property/>"), "{ops}: {xml}");
    }

    // Fix round 1, I2: the stored name `{urn:x}local` has at most 1024 bytes (7 + 1017); one byte more is 507.
    let other = format!("/dav/files/{ann}/drive/Documents/Shared/c.pdf");
    let named = |local: &str| set(&format!("<X:{local}>v</X:{local}>"));
    let at_bound = "n".repeat(1017);
    let answer = proppatch(&ann_client, &other, &named(&at_bound));
    assert_eq!(status_of(&answer.xml(), &format!("<{at_bound} xmlns=\"urn:x\"")), Some(200), "a name of 1024 bytes: {}", shown(&answer));
    let over = "n".repeat(1018);
    let answer = proppatch(&ann_client, &other, &named(&over));
    let xml = answer.xml();
    assert_eq!(status_of(&xml, &format!("<{over} xmlns=\"urn:x\"")), Some(507), "a name of 1025 bytes: {}", shown(&answer));
    assert!(propstat_of(&xml, &format!("<{over} ")).is_some_and(|part| part.contains("<D:insufficient-storage/>")), "{xml}");
}

/// P5 (spec 12): the privileges come from the rules as the signed-in user. Bob (a `reader` share of `Shared`) has `read`
/// (and `read-current-user-privilege-set`) only on `Shared/a.txt` and on `Shared/`; Ann (the owner) has each privilege
/// on the file.
#[test]
fn privileges_follow_the_rules() {
    let dav = DavApp::start();
    let (ann, bob) = (&dav.seeded.ann, &dav.seeded.bob);
    let body = prop_body("<D:current-user-privilege-set/>");
    for path in [format!("/dav/files/{bob}/drive/Shared/a.txt"), format!("/dav/files/{bob}/drive/Shared/")] {
        let answer = propfind(&dav.client(BOB), &path, Some("0"), &body);
        assert_eq!(answer.status, 207, "{path}: {}", shown(&answer));
        assert_eq!(privileges(&answer.xml()), ["read", "read-current-user-privilege-set"], "{path}: {}", shown(&answer));
    }
    let answer = propfind(&dav.client(ANN), &format!("/dav/files/{ann}/drive/Documents/Shared/a.txt"), Some("0"), &body);
    let all = ["read", "read-current-user-privilege-set", "write-content", "bind", "unbind", "write-properties"];
    assert_eq!(privileges(&answer.xml()), all, "{}", shown(&answer));
    assert!(!answer.xml().contains("<D:acl/>"), "no DAV:acl: {}", shown(&answer));
}

/// P6 (spec 13.2): Ann's PROPPATCH of `displayname` renames `b.txt` to `d.txt`; a bad name (`a/b`) is 400 and the other
/// op of the request is 424 with nothing written; Bob's rename is 403 `need-privileges` and the name stays.
#[test]
fn a_displayname_patch_renames() {
    let dav = DavApp::start();
    let (ann, bob) = (&dav.seeded.ann, &dav.seeded.bob);
    let client = dav.client(ANN);
    let folder = format!("/dav/files/{ann}/drive/Documents/Shared");
    let answer = proppatch(&client, &format!("{folder}/b.txt"), &set("<D:displayname>d.txt</D:displayname>"));
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    assert_eq!(status_of(&answer.xml(), "<D:displayname"), Some(200), "{}", shown(&answer));
    assert_eq!(propfind(&client, &format!("{folder}/b.txt"), Some("0"), "").status, 404, "the old name is gone");
    let answer = propfind(&client, &format!("{folder}/d.txt"), Some("0"), &prop_body("<D:displayname/>"));
    assert!(answer.xml().contains("<D:displayname>d.txt</D:displayname>"), "{}", shown(&answer));

    let answer = proppatch(&client, &format!("{folder}/d.txt"), &set("<D:displayname>a/b</D:displayname><X:color>red</X:color>"));
    let xml = answer.xml();
    assert_eq!(status_of(&xml, "<D:displayname"), Some(400), "{xml}");
    assert_eq!(status_of(&xml, "<color xmlns=\"urn:x\""), Some(424), "{xml}");
    let answer = propfind(&client, &format!("{folder}/d.txt"), Some("0"), &prop_body("<X:color xmlns:X=\"urn:x\"/>"));
    assert_eq!(status_of(&answer.xml(), "<color xmlns=\"urn:x\""), Some(404), "nothing was written: {}", shown(&answer));

    let answer = proppatch(&dav.client(BOB), &format!("/dav/files/{bob}/drive/Shared/d.txt"), &set("<D:displayname>e.txt</D:displayname>"));
    let xml = answer.xml();
    assert_eq!(status_of(&xml, "<D:displayname"), Some(403), "{xml}");
    assert!(propstat_of(&xml, "<D:displayname").is_some_and(|part| part.contains("<D:need-privileges/>")), "{xml}");
    assert_eq!(propfind(&client, &format!("{folder}/d.txt"), Some("0"), "").status, 207, "the name stays");
}

/// P7 (spec 13.2): the `DAV` header of each resource kind and its `Allow`.
#[test]
fn options_lists_the_classes() {
    let dav = DavApp::start();
    let ann = &dav.seeded.ann;
    let client = dav.client(ANN);
    let classes = "1, 2, 3, calendar-access, addressbook, calendar-auto-schedule, extended-mkcol";
    let file = "OPTIONS, GET, HEAD, PUT, DELETE, PROPFIND, PROPPATCH, COPY, MOVE, LOCK, UNLOCK";
    let folder = format!("{file}, MKCOL, REPORT");
    for (path, allow) in [
        (format!("/dav/files/{ann}/drive/Documents/Shared/a.txt"), file.to_string()),
        (format!("/dav/files/{ann}/drive/Documents/"), folder.clone()),
        (format!("/dav/files/{ann}/drive/"), folder.clone()),
        ("/dav/".to_string(), "OPTIONS, PROPFIND, REPORT".to_string()),
        (format!("/dav/principals/{ann}/"), "OPTIONS, PROPFIND, REPORT".to_string()),
    ] {
        let answer = client.send("OPTIONS", &path, &[], b"");
        assert_eq!(answer.status, 200, "{path}: {}", shown(&answer));
        assert_eq!(answer.header("DAV"), Some(classes), "{path}");
        assert_eq!(answer.header("Allow"), Some(allow.as_str()), "{path}");
    }
}

/// A `dav.hooks` entry of `drive` for the tests of fix round 1: a rename to `refused.txt` is refused with 409, to
/// `full.txt` with 507. At its first call for `touched.txt` the hook writes the row (its `_version` goes up between the
/// resolve and the write: a stale row, made at a fixed point); for `always.txt` it writes the row at each call (a second
/// stale row). Fix round 2 (N4): at its first call for `clash.txt` the hook makes a row `clash.txt` beside the row and
/// writes the row (the retry must find the new name), and for `twice.txt` it makes a marker row and writes the row, then
/// refuses at its second call (the retry must call the hook again). The first call of a name is marked by a row.
const HOOK: &str = "\nimport { newId } from 'ferrobase:server'\n\
registries.provide('dav.hooks', async (input, ctx) => {\n\
    const name = input.set ? input.set.name : undefined\n\
    const id = typeof input.resource === 'string' ? input.resource : null\n\
    if (name === 'refused.txt') return { refuse: { status: 409, reason: 'the name is taken' } }\n\
    if (name === 'full.txt') return { refuse: { status: 507, reason: 'over quota' } }\n\
    if (name === 'always.txt' && id !== null) await ctx.db.update('drive/items', id, { updated: 1 })\n\
    const touch = async (marker: string): Promise<boolean> => {\n\
        if (id === null) return false\n\
        const row = await ctx.db.get('drive/items', id)\n\
        if (row === null) return false\n\
        const found = await ctx.db.find('drive/items', { where: eq(item.name, marker) })\n\
        if (found.length > 0) return true\n\
        await ctx.db.create('drive/items', { id: newId(), name: marker, is_folder: false, owner: row.owner, parent: row.parent })\n\
        await ctx.db.update('drive/items', id, { updated: 1 })\n\
        return false\n\
    }\n\
    if (name === 'touched.txt') await touch('touched-marker')\n\
    if (name === 'clash.txt') await touch('clash.txt')\n\
    if (name === 'twice.txt' && (await touch('twice-marker'))) return { refuse: { status: 403, reason: 'the second call' } }\n\
    return { ok: true }\n\
})\n";

/// A seeded app whose `drive` package has [`HOOK`].
fn hooked_app() -> DavApp {
    DavApp::start_edited(
        |app| {
            let path = app.join("packages/drive/server/index.ts");
            let text = std::fs::read_to_string(&path).unwrap();
            std::fs::write(&path, text + HOOK).unwrap();
        },
        &[],
    )
}

/// The dead properties `X:color` and `X:new` of `path` for `client`, as their value or `None` for a 404.
fn colors(client: &DavClient, path: &str) -> (Option<String>, Option<String>) {
    let answer = propfind(client, path, Some("0"), &prop_body("<X:color xmlns:X=\"urn:x\"/><X:new xmlns:X=\"urn:x\"/>"));
    let xml = answer.xml();
    let value = |local: &str| {
        let start = format!("<{local} xmlns=\"urn:x\">");
        xml.split(&start).nth(1).and_then(|rest| rest.split(&format!("</{local}>")).next()).map(str::to_string)
    };
    (value("color"), value("new"))
}

/// Fix round 1, I1 (RFC 4918 section 9.2): a PROPPATCH with dead ops and a rename that the hook refuses after the dead
/// write leaves the dead properties as they were: the overwritten one has its old value and the new one is gone. The
/// answer has the refusal of the rename and 424 for the others. A 507 of the hook has `insufficient-storage` (M5). The
/// twin: the same request with a name that the hook takes writes both.
#[test]
fn a_refused_rename_leaves_the_dead_properties() {
    let dav = hooked_app();
    let client = dav.client(ANN);
    let file = format!("/dav/files/{}/drive/Documents/Shared/a.txt", dav.seeded.ann);
    let answer = proppatch(&client, &file, &set("<X:color>blue</X:color>"));
    assert_eq!(status_of(&answer.xml(), "<color xmlns=\"urn:x\""), Some(200), "{}", shown(&answer));

    let ops = |name: &str| set(&format!("<X:color>red</X:color><X:new>v</X:new><D:displayname>{name}</D:displayname>"));
    let answer = proppatch(&client, &file, &ops("refused.txt"));
    let xml = answer.xml();
    assert_eq!(status_of(&xml, "<D:displayname"), Some(409), "{xml}");
    assert_eq!(status_of(&xml, "<color xmlns=\"urn:x\""), Some(424), "{xml}");
    assert_eq!(status_of(&xml, "<new xmlns=\"urn:x\""), Some(424), "{xml}");
    assert_eq!(colors(&client, &file), (Some("blue".to_string()), None), "the dead write is undone");

    let answer = proppatch(&client, &file, &ops("full.txt"));
    let xml = answer.xml();
    assert_eq!(status_of(&xml, "<D:displayname"), Some(507), "{xml}");
    assert!(propstat_of(&xml, "<D:displayname").is_some_and(|part| part.contains("<D:insufficient-storage/>")), "{xml}");
    assert_eq!(colors(&client, &file), (Some("blue".to_string()), None), "the dead write is undone");

    let answer = proppatch(&client, &file, &ops("e.txt"));
    assert_eq!(status_of(&answer.xml(), "<D:displayname"), Some(200), "{}", shown(&answer));
    let renamed = file.replace("a.txt", "e.txt");
    assert_eq!(colors(&client, &renamed), (Some("red".to_string()), Some("v".to_string())), "both are written");
}

/// Fix round 1, M1 (spec 9.5): the row changes between the resolve and the write of a rename (the hook writes it): the
/// rename reads the row again and writes it one more time, and passes. A row that changes again before the second write
/// is 409, and nothing of the request is written.
#[test]
fn a_stale_rename_is_tried_again() {
    let dav = hooked_app();
    let client = dav.client(ANN);
    let folder = format!("/dav/files/{}/drive/Documents/Shared", dav.seeded.ann);
    let answer = proppatch(&client, &format!("{folder}/b.txt"), &set("<D:displayname>touched.txt</D:displayname>"));
    assert_eq!(status_of(&answer.xml(), "<D:displayname"), Some(200), "{}", shown(&answer));
    assert_eq!(propfind(&client, &format!("{folder}/touched.txt"), Some("0"), "").status, 207, "the row is renamed");

    let answer = proppatch(&client, &format!("{folder}/c.pdf"), &set("<X:color>red</X:color><D:displayname>always.txt</D:displayname>"));
    let xml = answer.xml();
    assert_eq!(status_of(&xml, "<D:displayname"), Some(409), "a second change: {xml}");
    assert_eq!(status_of(&xml, "<color xmlns=\"urn:x\""), Some(424), "{xml}");
    assert_eq!(colors(&client, &format!("{folder}/c.pdf")), (None, None), "nothing of the request is written");
}

/// Fix round 2, N4: the retry of a stale rename runs the sibling-name check and the hook again. The hook makes a row of
/// the new name beside the row (and writes the row): the retry finds it, and the rename is 409. For `twice.txt` the hook
/// refuses at its second call: the rename is 403 `need-privileges`, and the dead property of the request is not written.
#[test]
fn a_stale_rename_checks_again() {
    let dav = hooked_app();
    let client = dav.client(ANN);
    let folder = format!("/dav/files/{}/drive/Documents/Shared", dav.seeded.ann);
    let answer = proppatch(&client, &format!("{folder}/b.txt"), &set("<D:displayname>clash.txt</D:displayname>"));
    assert_eq!(status_of(&answer.xml(), "<D:displayname"), Some(409), "the new sibling holds the name: {}", shown(&answer));
    assert_eq!(propfind(&client, &format!("{folder}/b.txt"), Some("0"), "").status, 207, "the row keeps its name");

    let answer = proppatch(&client, &format!("{folder}/c.pdf"), &set("<X:color>red</X:color><D:displayname>twice.txt</D:displayname>"));
    let xml = answer.xml();
    assert_eq!(status_of(&xml, "<D:displayname"), Some(403), "the hook refuses at its second call: {xml}");
    assert_eq!(status_of(&xml, "<color xmlns=\"urn:x\""), Some(424), "{xml}");
    assert_eq!(colors(&client, &format!("{folder}/c.pdf")), (None, None), "nothing of the request is written");
}

/// The answer of the trim of the test seam (`POST /dav/_test/trim`, feature `test-support`): the count of the removed
/// rows of `_dav_props` and of `_dav_sync_names`.
fn trim(dav: &DavApp) -> serde_json::Value {
    let answer = dav.client(ANN).anonymous().send("POST", "/dav/_test/trim", &[], b"");
    assert_eq!(answer.status, 200, "{}", shown(&answer));
    serde_json::from_slice(&answer.body).unwrap_or_else(|_| panic!("no JSON answer: {}", shown(&answer)))
}

/// A web delete of the row `id` of `drive/items` by Ann, which must pass.
fn web_delete(dav: &DavApp, id: &str) {
    let answer = dav.sync_write(&dav.seeded.ann, serde_json::json!([{ "op": "delete", "collection": "drive/items", "id": id }]));
    assert!(answer["error"].is_null(), "the web delete failed: {answer}");
}

/// A `sync-collection` REPORT of `path` with `token` (none: a first sync) that must answer 207: its body.
fn sync_report(client: &DavClient, path: &str, token: Option<&str>) -> String {
    let token = token.map_or_else(|| "<D:sync-token/>".to_string(), |token| format!("<D:sync-token>{token}</D:sync-token>"));
    let body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><D:sync-collection xmlns:D="DAV:">{token}<D:sync-level>1</D:sync-level><D:prop><D:getetag/></D:prop></D:sync-collection>"#
    );
    let answer = client.send("REPORT", path, &[("Content-Type", "application/xml"), ("Depth", "0")], body.as_bytes());
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    answer.xml()
}

/// The `sync-token` of a multistatus.
fn token_of(xml: &str) -> String {
    let token = xml.split("<D:sync-token>").nth(1).and_then(|rest| rest.split("</D:sync-token>").next());
    token.unwrap_or_else(|| panic!("no sync-token in {xml}")).to_string()
}

/// T1 (spec 13.5): a web delete of `a.txt` leaves Ann's property in `_dav_props`; the trim removes it. The twin: Ann's
/// property of the live row `b.txt` stays.
#[test]
fn the_trim_removes_props_of_gone_rows() {
    let dav = DavApp::start();
    let client = dav.client(ANN);
    let folder = format!("/dav/files/{}/drive/Documents/Shared", dav.seeded.ann);
    for name in ["a.txt", "b.txt"] {
        let answer = proppatch(&client, &format!("{folder}/{name}"), &set("<X:color>blue</X:color>"));
        assert_eq!(status_of(&answer.xml(), "<color xmlns=\"urn:x\""), Some(200), "{name}: {}", shown(&answer));
    }
    web_delete(&dav, &dav.seeded.file_a);
    assert_eq!(trim(&dav), serde_json::json!({ "removed": 1, "names": 0 }));
    assert_eq!(colors(&client, &format!("{folder}/b.txt")).0.as_deref(), Some("blue"), "the property of a live row stays");
    assert_eq!(trim(&dav), serde_json::json!({ "removed": 0, "names": 0 }), "a second trim finds nothing");
}

/// T2 (Task 11 I3): the trim keeps the name of a gone member while a valid token can need its 404, and removes the names
/// of a gone folder. Ann's first sync of `Shared/` keeps the names of `a.txt`, `b.txt` and `c.pdf`. After a web delete of
/// `a.txt` the trim removes no name (its departure is above the horizon), and a sync with the token still gives 404 for
/// it. After a web delete of `Shared/` (the schema deletes the rows below) the trim removes the three names of the folder.
#[test]
fn the_trim_keeps_the_names_that_a_token_needs() {
    let dav = DavApp::start();
    let client = dav.client(ANN);
    let shared = format!("/dav/files/{}/drive/Documents/Shared/", dav.seeded.ann);
    let token = token_of(&sync_report(&client, &shared, None));
    web_delete(&dav, &dav.seeded.file_a);
    assert_eq!(trim(&dav), serde_json::json!({ "removed": 0, "names": 0 }), "a valid token needs the name of a.txt");
    let xml = sync_report(&client, &shared, Some(&token));
    let gone = xml.split("<D:response>").find(|part| part.contains(&format!("<D:href>{shared}a.txt</D:href>")));
    assert!(gone.is_some_and(|part| part.contains("HTTP/1.1 404")), "the trim kept the name of a.txt: {xml}");

    web_delete(&dav, &dav.seeded.shared_folder);
    assert_eq!(trim(&dav), serde_json::json!({ "removed": 0, "names": 3 }), "the folder is gone, so no sync of it can come");
}

/// T3 (Task 11 I3): a deleted user leaves rows in `_dav_props` and `_dav_sync_names`; the trim removes them. The twin:
/// Ann's property of the same file stays. The delete keeps Bob's row in the state "deleted" (core spec 6a), so the trim
/// takes a deleted row as gone, not only a row that is not there.
#[test]
fn the_trim_removes_the_rows_of_a_gone_user() {
    let dav = DavApp::start();
    let (ann, bob) = (dav.client(ANN), dav.client(BOB));
    let anns_file = format!("/dav/files/{}/drive/Documents/Shared/a.txt", dav.seeded.ann);
    let bobs_shared = format!("/dav/files/{}/drive/Shared/", dav.seeded.bob);
    for (client, path) in [(&ann, anns_file.clone()), (&bob, format!("{bobs_shared}a.txt"))] {
        let answer = proppatch(client, &path, &set("<X:color>blue</X:color>"));
        assert_eq!(status_of(&answer.xml(), "<color xmlns=\"urn:x\""), Some(200), "{}", shown(&answer));
    }
    sync_report(&bob, &bobs_shared, None);
    let deleted = common::auth_json(dav.data.path(), &["delete-user", "--user", &dav.seeded.bob], "");
    assert_eq!(deleted["ok"], true, "{deleted}");
    let users = dav.sync_rows(&dav.seeded.ann, "users");
    let bobs_row = users.iter().find(|row| row["id"] == dav.seeded.bob.as_str());
    assert_eq!(bobs_row.map(|row| row["deleted"].clone()), Some(serde_json::Value::Bool(true)), "Bob's row stays as deleted: {users:?}");
    assert_eq!(trim(&dav), serde_json::json!({ "removed": 1, "names": 3 }));
    assert_eq!(colors(&ann, &anns_file).0.as_deref(), Some("blue"), "Ann's property stays");
}
