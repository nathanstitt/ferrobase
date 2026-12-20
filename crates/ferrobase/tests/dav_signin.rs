//! The sign-in, the well-known paths, the paths of a user, the checked mapping and the aliases of the DAV package (plan
//! dav-2, Task 6, S1-S9; DAV spec sections 9.6, 10, 11 and 12). S10 is in `dav_files.rs` (Task 8: a write calls the hook).
//!
//! Test rules: no sleep, no poll, no time bound. Each wait is on a ready line, an answer or the end of a process. No
//! password and no `Authorization` header goes into a failure message: each assert names a status, a header of the
//! answer or a body of the answer.
#![cfg(unix)]
#[allow(dead_code, reason = "the helpers of all the tests of the binary; this file uses some of them")]
mod common;
#[allow(dead_code, reason = "the harness of all the DAV tests; this file uses a part of it")]
mod dav_support;
#[path = "common/dev.rs"]
#[allow(dead_code, reason = "the harness is shared with the tests of the dev session; S9 uses its routers")]
mod dev;

use std::path::Path;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, header};
use dav_support::{DavAnswer, DavApp, DavClient, SEED_PASSWORD};
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::{Value, json};
use tower::ServiceExt as _;

const ANN: &str = "ann@example.test";
const BOB: &str = "bob@example.test";
const DEPTH_0: [(&str, &str); 1] = [("Depth", "0")];

/// The challenge of each 401 with the default realm.
const CHALLENGE: &str = r#"Basic realm="Ferrobase", charset="UTF-8""#;

/// The `PROPFIND` with `Depth: 0` of `path` by `client`.
fn propfind(client: &DavClient, path: &str) -> DavAnswer {
    client.send("PROPFIND", path, &DEPTH_0, b"")
}

/// The status and the body of an answer, for a failure message.
fn shown(answer: &DavAnswer) -> String {
    format!("{} {}", answer.status, answer.xml())
}

/// The `current-user-principal` element whose href is `href`.
fn principal_element(href: &str) -> String {
    format!("<D:current-user-principal><D:href>{href}</D:href></D:current-user-principal>")
}

/// S1: no header, a `Bearer`, and a Basic header that does not decode are each 401 with the challenge, on `PROPFIND`,
/// `OPTIONS` and `GET`; the realm is `pkg.dav.realm`. The twin of a refusal is S2 (the password passes).
#[test]
fn no_credentials_get_the_challenge() {
    let dav = DavApp::start();
    let files = format!("/dav/files/{}/drive/", dav.seeded.ann);
    let anonymous = dav.client(ANN).anonymous();
    let headers: [&[(&str, &str)]; 3] = [&[], &[("Authorization", "Bearer x")], &[("Authorization", "Basic !!!")]];
    for (method, path) in [("PROPFIND", "/dav/"), ("OPTIONS", "/dav/"), ("GET", files.as_str())] {
        for (index, header) in headers.iter().enumerate() {
            let answer = anonymous.send(method, path, header, b"");
            assert_eq!(answer.status, 401, "{method} {path}, case {index}: {}", shown(&answer));
            assert_eq!(answer.header("WWW-Authenticate"), Some(CHALLENGE), "{method} {path}, case {index}");
        }
    }
    drop(dav);

    let home = DavApp::start_with(&["pkg.dav.realm=Home"]);
    let answer = home.client(ANN).anonymous().send("PROPFIND", "/dav/", &DEPTH_0, b"");
    assert_eq!(answer.status, 401, "{}", shown(&answer));
    assert_eq!(answer.header("WWW-Authenticate"), Some(r#"Basic realm="Home", charset="UTF-8""#));
}

/// S2 (B3): Ann's account password passes (207 with her principal); a wrong one is 401; after
/// `auth.throttle.accountFailures` (3) failures the next is 429 with `Retry-After`. The throttle counts by the peer
/// address of the connection, which the core gives the package.
#[test]
fn the_throttle_and_the_password() {
    const LIMIT: usize = 3;
    let dav = DavApp::start_with(&[&format!("auth.throttle.accountFailures={LIMIT}")]);
    let ann = &dav.seeded.ann;
    let answer = propfind(&dav.client(ANN), "/dav/");
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    assert!(answer.xml().contains(&principal_element(&format!("/dav/principals/{ann}/"))), "{}", shown(&answer));

    let wrong = dav.client_with(ANN, "aaaa-aaaa-aaaa-aaaa-aaaa");
    let statuses: Vec<u16> = (0..LIMIT).map(|_| propfind(&wrong, "/dav/").status).collect();
    assert_eq!(statuses, [401; LIMIT]);
    let limited = propfind(&wrong, "/dav/");
    assert_eq!(limited.status, 429, "{}", shown(&limited));
    assert!(limited.header("Retry-After").and_then(|seconds| seconds.parse::<u64>().ok()).is_some_and(|seconds| seconds > 0));
}

/// An app password of `name` (an email of the seed), made as a client makes it: the sign-in, then R54. Its id and its
/// text; the text is the secret, and no message names it.
fn app_password(dav: &DavApp, name: &str) -> (String, String) {
    let url = &dav.server.url;
    let signed = ureq::post(&format!("{url}/api/auth/sign-in"))
        .set("Content-Type", "application/json")
        .send_string(&json!({ "name": name, "password": SEED_PASSWORD }).to_string())
        .unwrap_or_else(|_| panic!("the sign-in failed"));
    let body: Value = serde_json::from_str(&signed.into_string().unwrap()).unwrap();
    let access = body["accessToken"].as_str().expect("an access token").to_string();
    let made = ureq::post(&format!("{url}/api/auth/app-passwords"))
        .set("Content-Type", "application/json")
        .set("Authorization", &format!("Bearer {access}"))
        .send_string(&json!({ "name": "a phone" }).to_string())
        .unwrap_or_else(|_| panic!("R54 refused"));
    let body: Value = serde_json::from_str(&made.into_string().unwrap()).unwrap();
    (body["id"].as_str().expect("an id").to_string(), body["password"].as_str().expect("a text").to_string())
}

/// S3: an app password made through R54 signs in; after its row is deleted through sync it is 401.
#[test]
fn an_app_password_signs_in() {
    let dav = DavApp::start();
    let (id, text) = app_password(&dav, ANN);
    let phone = dav.client_with(ANN, &text);
    let answer = propfind(&phone, "/dav/");
    assert_eq!(answer.status, 207, "{}", shown(&answer));

    let deleted = dav.sync_write(&dav.seeded.ann, json!([{ "op": "delete", "collection": "app_passwords", "id": id }]));
    assert!(deleted["error"].is_null(), "the delete of the app password failed: {deleted}");
    let answer = propfind(&phone, "/dav/");
    assert_eq!(answer.status, 401, "{}", shown(&answer));
    assert_eq!(answer.header("WWW-Authenticate"), Some(CHALLENGE));
}

/// S4: each method on each well-known path is 301 to `/dav/` with no credentials and no challenge.
#[test]
fn well_known_redirects_with_no_credentials() {
    let dav = DavApp::start();
    let anonymous = dav.client(ANN).anonymous();
    for path in ["/.well-known/caldav", "/.well-known/carddav"] {
        for method in ["GET", "PROPFIND", "OPTIONS"] {
            let answer = anonymous.send(method, path, &[], b"");
            assert_eq!(answer.status, 301, "{method} {path}: {}", shown(&answer));
            assert_eq!(answer.header("Location"), Some("/dav/"), "{method} {path}");
            assert_eq!(answer.header("WWW-Authenticate"), None, "{method} {path}");
        }
    }
}

/// S5 (spec ruling 12): a path with another user's id is 404; the user's own paths are 207. Carl, who has no row, gets
/// 404 for Ann's file through Ann's path too.
#[test]
fn another_users_path_is_404() {
    let dav = DavApp::start();
    let (ann, bob) = (&dav.seeded.ann, &dav.seeded.bob);
    let bob_client = dav.client(BOB);
    for path in [
        format!("/dav/principals/{ann}/"),
        format!("/dav/files/{ann}/drive/"),
        format!("/dav/files/{ann}/"),
        format!("/dav/files/{ann}/drive/Shared/a.txt"),
    ] {
        let answer = propfind(&bob_client, &path);
        assert_eq!(answer.status, 404, "{path}: {}", shown(&answer));
    }
    for path in [format!("/dav/principals/{bob}/"), format!("/dav/files/{bob}/drive/"), format!("/dav/files/{bob}/drive/Shared/a.txt")] {
        let answer = propfind(&bob_client, &path);
        assert_eq!(answer.status, 207, "{path}: {}", shown(&answer));
        assert!(answer.xml().contains(&format!("<D:href>{path}</D:href>")), "{path}: {}", shown(&answer));
    }
    // Ann's own path to the file, and Bob's path to a file that he cannot read (a folder of Ann that holds no share).
    let answer = propfind(&dav.client(ANN), &format!("/dav/files/{ann}/drive/Documents/Shared/a.txt"));
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    let answer = propfind(&bob_client, &format!("/dav/files/{bob}/drive/Documents/Shared/a.txt"));
    assert_eq!(answer.status, 404, "Documents is not a root of Bob: {}", shown(&answer));
    let answer = propfind(&dav.client("carl@example.test"), &format!("/dav/files/{}/drive/Shared/a.txt", dav.seeded.carl));
    assert_eq!(answer.status, 404, "Carl has no share: {}", shown(&answer));
}

/// The writeResult error of an update of `set` on the row `id` of `drive/items` by Ann, which must pass.
fn ann_updates(dav: &DavApp, id: &str, set: Value) {
    let answer = dav.sync_write(&dav.seeded.ann, json!([{ "op": "update", "collection": "drive/items", "id": id, "set": set }]));
    assert!(answer["error"].is_null(), "the update of {id} failed: {answer}");
}

/// S5b (spec ruling 17, plan ruling 13): a row whose `deletedAt` column is set is missing: a file, and a shared root. The
/// twin: before the soft delete each path is 207, and a file beside the deleted one stays 207.
#[test]
fn a_soft_deleted_row_is_missing() {
    let dav = DavApp::start();
    let (ann, bob) = (&dav.seeded.ann, &dav.seeded.bob);
    let file = format!("/dav/files/{ann}/drive/Documents/Shared/a.txt");
    let other = format!("/dav/files/{ann}/drive/Documents/Shared/b.txt");
    let shared_root = format!("/dav/files/{bob}/drive/Shared/");
    for (client, path) in [(dav.client(ANN), &file), (dav.client(ANN), &other), (dav.client(BOB), &shared_root)] {
        let answer = propfind(&client, path);
        assert_eq!(answer.status, 207, "{path} before the delete: {}", shown(&answer));
    }
    ann_updates(&dav, &dav.seeded.file_a, json!({ "trashed_at": 1_700_000_000_000_i64 }));
    assert_eq!(propfind(&dav.client(ANN), &file).status, 404, "the soft-deleted file");
    assert_eq!(propfind(&dav.client(ANN), &other).status, 207, "the file beside it");
    ann_updates(&dav, &dav.seeded.shared_folder, json!({ "trashed_at": 1_700_000_000_000_i64 }));
    let answer = propfind(&dav.client(BOB), &shared_root);
    assert_eq!(answer.status, 404, "the soft-deleted shared root: {}", shown(&answer));
}

/// S5c (plan ruling 15): two rows of one name in one folder: the first in id order keeps the name, the second has the
/// name `<stem> (<last 6 id characters>).<ext>`; the shown name of the first is no path.
#[test]
fn a_duplicate_name_is_shown_with_its_id() {
    let dav = DavApp::start();
    let ann = &dav.seeded.ann;
    let seeded = ferrobase_data::seed::seed_row_id("drive", dav_support::SEED_ENV, "b.txt").unwrap();
    let copy = ferrobase_sync::test_support::test_id("second-b");
    let row = json!({ "id": copy, "name": "b.txt", "is_folder": false, "owner": ann, "parent": dav.seeded.shared_folder });
    let answer = dav.sync_write(ann, json!([{ "op": "insert", "collection": "drive/items", "row": row }]));
    assert!(answer["error"].is_null(), "the insert failed: {answer}");
    let (first, second) = if seeded < copy { (seeded, copy) } else { (copy, seeded) };
    let tail = |id: &str| id[id.len() - 6..].to_string();
    let folder = format!("/dav/files/{ann}/drive/Documents/Shared");
    let client = dav.client(ANN);
    let answer = propfind(&client, &format!("{folder}/b.txt"));
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    let answer = propfind(&client, &format!("{folder}/b%20({}).txt", tail(&second)));
    assert_eq!(answer.status, 207, "the second row has its shown name: {}", shown(&answer));
    assert!(answer.xml().contains(&format!("<D:href>{folder}/b%20({}).txt</D:href>", tail(&second))), "{}", shown(&answer));
    let answer = propfind(&client, &format!("{folder}/b%20({}).txt", tail(&first)));
    assert_eq!(answer.status, 404, "the first row keeps its real name: {}", shown(&answer));
}

/// The `dav_mapping_invalid` lines of `lines`.
fn invalid_lines(lines: &[Value]) -> Vec<&Value> {
    lines.iter().filter(|line| line["fields"]["event"] == "dav_mapping_invalid").collect()
}

/// `text` of the file `path` of `app` with `from` replaced by `to`; the file must hold `from`.
fn replace_in(app: &Path, path: &str, from: &str, to: &str) {
    let file = app.join(path);
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains(from), "{path} has no {from}");
    std::fs::write(&file, text.replace(from, to)).unwrap();
}

/// S6 (spec 9.6, ruling 19): an entry whose `folder` names a text field is left out with one `dav_mapping_invalid` line
/// (`field: folder`) for the generation, also after three requests, and its paths are 404. The twin (the entry of the
/// example serves) is S7, which has the same entry unchanged.
#[test]
fn a_bad_entry_is_left_out() {
    let (dav, log) = DavApp::start_logged(|app| replace_in(app, "packages/drive/server/index.ts", "folder: 'is_folder'", "folder: 'name'"));
    let path = format!("/dav/files/{}/drive/", dav.seeded.ann);
    for _ in 0..3 {
        let answer = propfind(&dav.client(ANN), &path);
        assert_eq!(answer.status, 404, "{}", shown(&answer));
    }
    let lines = log.stop(dav);
    let invalid = invalid_lines(&lines);
    assert_eq!(invalid.len(), 1, "{invalid:?}");
    assert_eq!(invalid[0]["fields"]["entry"], "drive", "{}", invalid[0]);
    assert_eq!(invalid[0]["fields"]["field"], "folder", "{}", invalid[0]);
}

/// S7 (ruling 11): a JS package `stray` (a peer of `dav`) gives a `dav.files` entry that names `drive/items`: it is left
/// out (`collection`: owned by `drive`), and its paths are 404; the `drive` entry serves (207 for its root and a file).
#[test]
fn an_entry_of_another_package_is_left_out() {
    let (dav, log) = DavApp::start_logged(|app| {
        let dir = app.join("packages/stray");
        std::fs::create_dir_all(dir.join("server")).unwrap();
        std::fs::write(
            dir.join("manifest.ts"),
            "export default { name: 'stray', version: '1.0.0', description: 'A package that names a collection of drive', \
             peerVersions: { ferrobase: '*', dav: '*' }, server: 'server/index.ts' }\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("server/index.ts"),
            "import { registries } from 'ferrobase:server'\n\
             registries.provide('dav.files', { name: 'stray', items: { collection: 'drive/items', parent: 'parent', name: 'name', \
             folder: 'is_folder', file: 'file', owner: 'owner' } })\n",
        )
        .unwrap();
    });
    let ann = dav.seeded.ann.clone();
    let client = dav.client(ANN);
    for path in [format!("/dav/files/{ann}/stray/"), format!("/dav/files/{ann}/stray/Documents/")] {
        let answer = propfind(&client, &path);
        assert_eq!(answer.status, 404, "{path}: {}", shown(&answer));
    }
    for path in [format!("/dav/files/{ann}/drive/"), format!("/dav/files/{ann}/drive/Documents/Shared/a.txt")] {
        let answer = propfind(&client, &path);
        assert_eq!(answer.status, 207, "{path}: {}", shown(&answer));
    }
    let lines = log.stop(dav);
    let invalid = invalid_lines(&lines);
    assert_eq!(invalid.len(), 1, "{invalid:?}");
    let fields = &invalid[0]["fields"];
    assert_eq!((fields["entry"].as_str(), fields["field"].as_str()), (Some("stray"), Some("collection")), "{}", invalid[0]);
    assert!(fields["reason"].as_str().is_some_and(|reason| reason.contains("owned by the package drive")), "{}", invalid[0]);
}

/// S8 (spec 10.3): a `PROPFIND` below the alias `/drive` with Basic is served by `dav` and each href starts with
/// `/drive/`; a browser's `GET /drive/` with no `Authorization` gets the page of the web shell.
#[test]
fn an_alias_serves_dav_and_the_browser_gets_the_page() {
    let dav = DavApp::start();
    let ann = &dav.seeded.ann;
    let answer = propfind(&dav.client(ANN), &format!("/drive/files/{ann}/drive/"));
    assert_eq!(answer.status, 207, "{}", shown(&answer));
    let xml = answer.xml();
    let hrefs: Vec<&str> = xml.split("<D:href>").skip(1).filter_map(|part| part.split("</D:href>").next()).collect();
    assert!(!hrefs.is_empty(), "{xml}");
    assert!(hrefs.iter().all(|href| href.starts_with("/drive/")), "{hrefs:?}");
    assert!(hrefs.contains(&format!("/drive/files/{ann}/drive/").as_str()), "{hrefs:?}");

    let page = |path: &str| match ureq::get(&format!("{}{path}", dav.server.url)).set("Accept", "text/html").call() {
        Ok(response) | Err(ureq::Error::Status(_, response)) => (response.status(), response.into_string().unwrap()),
        Err(ureq::Error::Transport(transport)) => panic!("GET {path}: no answer ({})", transport.kind()),
    };
    let index = page("/");
    assert_eq!(index.0, 200);
    assert!(index.1.to_ascii_lowercase().contains("<html"), "{index:?}");
    assert_eq!(page("/drive/"), index, "a browser gets the page of the web shell");
}

/// The files of the operator package `locker`: one items collection of its own and a `dav.files` entry for it.
const LOCKER: [(&str, &str); 4] = [
    (
        "manifest.ts",
        "import { defineManifest } from '@ferrobase/client/manifest'\n\
         export default defineManifest({ name: 'locker', version: '1.0.0', description: 'A second file entry', \
         peerVersions: { ferrobase: '*', dav: '*' }, server: 'server/index.ts' })\n",
    ),
    (
        "schema.ts",
        "import { bool, collection, defineSchema, eq, file, relation, text, user } from '@ferrobase/client/schema'\n\
         export default defineSchema({\n\
             items: collection({\n\
                 fields: {\n\
                     parent: relation('items', { onDelete: 'cascade' }),\n\
                     name: text({ required: true }),\n\
                     is_folder: bool({ required: true }),\n\
                     file: file(),\n\
                     owner: relation('users', { required: true, onDelete: 'cascade' }),\n\
                 },\n\
                 indexes: [{ fields: ['parent'] }],\n\
                 rules: {\n\
                     read: (item) => eq(item.owner, user.id),\n\
                     create: (item) => eq(item.owner, user.id),\n\
                     update: (item) => eq(item.owner, user.id),\n\
                     delete: (item) => eq(item.owner, user.id),\n\
                 },\n\
             }),\n\
         })\n",
    ),
    (
        "migrations/0001_init.sql",
        "-- ferrobase migration, format 1\n\
         -- up\n\
         CREATE TABLE \"locker_items\" (\n\
         \x20   \"id\" TEXT PRIMARY KEY NOT NULL,\n\
         \x20   \"file\" TEXT CONSTRAINT \"ck_locker_items_file\" CHECK (length(\"file\") = 26),\n\
         \x20   \"is_folder\" INTEGER NOT NULL CONSTRAINT \"ck_locker_items_is_folder\" CHECK (\"is_folder\" IN (0, 1)),\n\
         \x20   \"name\" TEXT NOT NULL,\n\
         \x20   \"owner\" TEXT NOT NULL REFERENCES \"users\"(\"id\") ON DELETE CASCADE,\n\
         \x20   \"parent\" TEXT REFERENCES \"locker_items\"(\"id\") ON DELETE CASCADE,\n\
         \x20   \"_version\" INTEGER NOT NULL DEFAULT 1,\n\
         \x20   \"_seq\" INTEGER NOT NULL DEFAULT 0\n\
         ) STRICT;\n\
         CREATE INDEX \"ix_locker_items:parent\" ON \"locker_items\" (\"parent\");\n\
         CREATE INDEX \"ix_locker_items:_seq\" ON \"locker_items\" (\"_seq\");\n\
         -- down\n\
         -- This step loses the data of: locker_items\n\
         -- This step frees the files of: locker/items.file\n\
         DROP TABLE \"locker_items\";\n",
    ),
    (
        "server/index.ts",
        "import { registries } from 'ferrobase:server'\n\
         registries.provide('dav.files', { name: 'locker', items: { collection: 'locker/items', parent: 'parent', name: 'name', \
         folder: 'is_folder', file: 'file', owner: 'owner' } })\n",
    ),
];

/// S12 (fix round 1, I1): a live install makes a new pool, which counts its generations from 0 again. The mapping of the
/// new pool is read again: the entry that the installed package gives then serves. Before the install it is 404 (the
/// twin), and the first request fills the cache with the mapping of the old pool.
#[test]
fn a_live_install_serves_its_entry() {
    let dav = DavApp::start();
    let path = format!("/dav/files/{}/locker/", dav.seeded.ann);
    assert_eq!(propfind(&dav.client(ANN), &format!("/dav/files/{}/drive/", dav.seeded.ann)).status, 207);
    let answer = propfind(&dav.client(ANN), &path);
    assert_eq!(answer.status, 404, "no entry before the install: {}", shown(&answer));

    let package = dav.app.path().join("operator/locker");
    for (file, text) in LOCKER {
        let target = package.join(file);
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(target, text).unwrap();
    }
    let mut install = common::ferrobase(&["package", "install", package.to_str().unwrap()]);
    install.arg("--app").arg(dav.app.path()).arg("--data").arg(dav.data.path()).arg("--json");
    let output = common::guarded_output(&mut install);
    let done: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
    assert_eq!(done["state"], "done", "{done} {}", String::from_utf8_lossy(&output.stderr));

    let answer = propfind(&dav.client(ANN), &path);
    assert_eq!(answer.status, 207, "the entry of the new pool serves: {}", shown(&answer));
    let answer = propfind(&dav.client(ANN), &format!("/dav/files/{}/drive/", dav.seeded.ann));
    assert_eq!(answer.status, 207, "the drive entry still serves: {}", shown(&answer));
}

/// One request through `router` as a connection from `peer`: the status and the body as text.
async fn send(router: axum::Router, mut request: Request<Body>, peer: &str) -> (u16, String) {
    request.extensions_mut().insert(ConnectInfo(format!("{peer}:50000").parse::<std::net::SocketAddr>().unwrap()));
    let response = tokio::time::timeout(HANG_GUARD, router.oneshot(request)).await.expect("no answer within the hang guard").unwrap();
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// S9 (spec 7.2, 11): Basic over plain HTTP from a peer that is not loopback is 403 `insecure_transport` on `/dav/` and
/// on the alias `/drive/`: the core's rule runs before `dav`, also for the claim. The twin: the same requests from
/// loopback reach `dav` (401 with the challenge: the dev session has no user of that name).
#[tokio::test]
async fn the_transport_rule_holds() {
    let h = dev::Harness::start(&dev::repo().join("example"), &[], |_| {}).await;
    let ask = |path: &str| {
        Request::builder()
            .method("PROPFIND")
            .uri(path)
            .header(header::AUTHORIZATION, format!("Basic {}", data_encoding::BASE64.encode(b"ann@example.test:a password")))
            .header(header::HOST, format!("127.0.0.1:{}", h.port))
            .header("Depth", "0")
            .body(Body::empty())
            .unwrap()
    };
    for path in ["/dav/", "/drive/files/x/drive/"] {
        let (status, body) = send(h.plain_peers_loopback.clone(), ask(path), "10.9.9.8").await;
        let code: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        assert_eq!((status, code["error"]["code"].as_str()), (403, Some("insecure_transport")), "{path}: {body}");
        let (status, body) = send(h.plain_peers_loopback.clone(), ask(path), "127.0.0.1").await;
        assert_eq!(status, 401, "{path} from loopback reaches dav: {body}");
        assert!(body.contains("<F:code>unauthorized</F:code>"), "{path}: {body}");
    }
    h.stop().await;
}
