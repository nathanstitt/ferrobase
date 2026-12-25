//! The router and its shards end to end (plan 9-2, Task 10) [Security]: E1-E6, the checks X1-X3 of the task, and the
//! numbers of B7. E10 is the end to end test of plan 9-3 (Task 12): TLS by ACME, a mail connection and a move.
//!
//! The scene is the real router and the real shards with four orgs of one app: `a1`, `a2` and `a3` of the shared plan
//! `basic` (one shard), and `s1` of the plan `solo`, which does not share (a shard of its own). E1-E4 and E6 run the
//! router's parts in the test's process (the `World` of `tests/org_ops.rs`), over `Privileged::Direct` or over the
//! in-process helper of ruling 41, and reach each org through `Front::connection` (an in-memory stream with a loopback
//! peer): the path of a client. E5, X1 and E10 run the binary `ferrobase-router serve` on a root that a `World` made,
//! and reach it over TCP on loopback (port 0).
//!
//! A row of an org is a note of the app's package `demo` (`POST /api/demo/note`, a public route). An org reads its rows
//! through a sync socket of its own host (the WebSocket client and the protocol frames of the core tests,
//! `tokio-tungstenite`), with the token of its first superuser: the link of the create sets the password, and the
//! sign-in gives the token, each at the org's own host.
//!
//! X1, E5 (both tests), E6, E10 and B7 run on Linux only: they read `/proc` (the descriptors and their flags, the command lines
//! and the start times of processes, the memory of a shard), and the job pid files of R-9-2 exist only on Linux. E1-E4
//! run on each system.
//!
//! Test rules: no sleep, no poll of time, no fixed port, no random input; `HANG_GUARD` is a failure path only (the one
//! poll is the bounded wait of the drop of a router child for the end of the processes that it killed). Each "does not
//! see" has a twin that sees the item in its own org, so a test that wrote nothing cannot pass. Each child is killed on
//! each path (ruling 57): a `World` kills its shards at its drop; a router child has `kill_on_drop`, and the drop of the
//! test `Router` kills each shard and job of its pid files and waits for their end.
use std::collections::{BTreeMap, BTreeSet};
#[cfg(target_os = "linux")]
use std::path::{Path, PathBuf};

use ferrobase_router::{
    lifecycle::{LifeEvent, RouteState},
    supervise::ShardHandle,
};
use ferrobase_sync::{
    protocol::PROTOCOL_VERSION,
    test_support::{HANG_GUARD, test_id},
};
use futures_util::{SinkExt as _, StreamExt as _};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest as _};

use crate::org_ops::{Mode, OWNER, World, dechunk, start_of, token_of};

/// The orgs of the shared plan `basic`: one shard.
pub(crate) const SHARED: [&str; 3] = ["a1", "a2", "a3"];

/// The org of the plan `solo` (`shared = false`): a shard of its own.
const SOLO: &str = "s1";

/// Each org of the scene.
const ORGS: [&str; 4] = ["a1", "a2", "a3", "s1"];

/// The password that the link of the first superuser of `slug` sets: each org has its own.
fn password(slug: &str) -> String {
    format!("a long passphrase of the end to end test for {slug}")
}

/// The title of the seed note of the package `demo` (`seed.ts`: the note `n1`, "first"), which each org has from its
/// first open. The exact set of the rows of an org leaves it out.
const SEED_TITLE: &str = "first";

/// The peer of each in-memory client: loopback, which the front permits.
const PEER: &str = "127.0.0.1:40000";

/// A sync socket through the front.
type Socket = tokio_tungstenite::WebSocketStream<tokio::io::DuplexStream>;

/// The router of a test with its four orgs, and the access token and the refresh token of the first superuser of each
/// org.
pub(crate) struct Scene {
    pub(crate) world: World,
    tokens: BTreeMap<&'static str, String>,
    refresh: BTreeMap<&'static str, String>,
}

/// Makes the four orgs of the scene in `world`, and gives the token of the one-time link of each first superuser. The
/// solo org comes second, while the shared shard has room: a placement that shared it would put it there.
async fn create_orgs(world: &World) -> BTreeMap<&'static str, String> {
    let mut links = BTreeMap::new();
    for slug in ["a1", SOLO, "a2", "a3"] {
        let plan = if slug == SOLO { "solo" } else { "basic" };
        let answer = world.create(slug, plan).await;
        links.insert(slug, token_of(&answer["owner"]));
    }
    links
}

/// The scene: a router in `mode` with its four orgs, each first superuser signed in at its own host.
pub(crate) async fn scene(mode: Mode) -> Scene {
    let world = World::start(mode).await;
    let (mut tokens, mut refresh) = (BTreeMap::new(), BTreeMap::new());
    for (slug, link) in create_orgs(&world).await {
        let (access, again) = sign_in(&world, slug, &link).await;
        tokens.insert(slug, access);
        refresh.insert(slug, again);
    }
    Scene { world, tokens, refresh }
}

/// Sets the password of the first superuser of `slug` with the token `link` of its one-time link, signs in, and gives
/// the access token and the refresh token. Each request goes to the host of `slug`.
async fn sign_in(world: &World, slug: &str, link: &str) -> (String, String) {
    let body = json!({ "token": link, "password": password(slug) });
    let (status, text) = world.http(slug, "POST", "/api/auth/password/reset/confirm", Some(&body)).await;
    assert_eq!(status, 204, "the link of {slug} at its own host: {text}");
    let body = json!({ "name": OWNER, "password": password(slug) });
    let (status, text) = world.http(slug, "POST", "/api/auth/sign-in", Some(&body)).await;
    assert_eq!(status, 200, "the sign-in of {slug} at its own host: {text}");
    let answer: Value = serde_json::from_str(&dechunk(&text)).unwrap_or_else(|_| panic!("the sign-in answer of {slug}: {text}"));
    let token = |name: &str| answer[name].as_str().unwrap_or_else(|| panic!("a {name} of {slug}: {answer}")).to_string();
    (token("accessToken"), token("refreshToken"))
}

/// The body of the note `name`.
pub(crate) fn note(name: &str) -> Value {
    json!({ "id": test_id(name), "title": name })
}

/// Writes the note `name` in `slug` at its own host, and gives its id.
pub(crate) async fn write_note(world: &World, slug: &str, name: &str) -> String {
    let (status, text) = world.http(slug, "POST", "/api/demo/note", Some(&note(name))).await;
    assert_eq!(status, 200, "the note {name} of {slug}: {text}");
    test_id(name)
}

/// The bytes of a request `method path` with the JSON `body`, and a `Host` header of `host` (none for `None`).
fn request(host: Option<&str>, method: &str, path: &str, body: &Value) -> Vec<u8> {
    let body = body.to_string();
    let host = host.map_or_default(|host| format!("Host: {host}\r\n"));
    format!(
        "{method} {path} HTTP/1.1\r\n{host}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

/// Sends `bytes` on `stream` and reads the answer to its end: the status and the body.
async fn exchange<S: AsyncRead + AsyncWrite + Unpin>(mut stream: S, bytes: &[u8]) -> (u16, String) {
    let run = async {
        stream.write_all(bytes).await.unwrap();
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).await.unwrap();
        answer
    };
    let answer = String::from_utf8(tokio::time::timeout(HANG_GUARD, run).await.expect("the answer came")).unwrap();
    let status = answer.split(' ').nth(1).and_then(|code| code.parse().ok()).unwrap_or_else(|| panic!("no status: {answer}"));
    let body = answer.split_once("\r\n\r\n").map_or_default(|(_, body)| dechunk(body));
    (status, body)
}

/// The status of a write of the note `name` with the `Host` header `host` (none for `None`), through the front.
async fn stray_note(world: &World, host: Option<&str>, name: &str) -> u16 {
    let (client, server) = tokio::io::duplex(1 << 16);
    ferrobase_spawn::spawn(world.front.clone().connection(server, PEER.parse().unwrap()));
    exchange(client, &request(host, "POST", "/api/demo/note", &note(name))).await.0
}

/// The next text frame of `socket`, as JSON.
async fn next_frame(socket: &mut Socket) -> Value {
    loop {
        match tokio::time::timeout(HANG_GUARD, socket.next()).await.expect("a frame came") {
            Some(Ok(Message::Text(text))) => return serde_json::from_str(&text).unwrap(),
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
            other => panic!("no text frame: {other:?}"),
        }
    }
}

/// A sync socket of `slug` through the front, at its own host, after `hello` with the token of the scene and its `ready`.
async fn sync_socket(scene: &Scene, slug: &str) -> Socket {
    let (client, server) = tokio::io::duplex(1 << 16);
    ferrobase_spawn::spawn(scene.world.front.clone().connection(server, PEER.parse().unwrap()));
    let request = format!("ws://{slug}.example.test/ws").into_client_request().unwrap();
    let upgrade = tokio::time::timeout(HANG_GUARD, tokio_tungstenite::client_async(request, client)).await.expect("the upgrade ended");
    let (mut socket, _) = upgrade.unwrap_or_else(|error| panic!("the upgrade of {slug}: {error}"));
    let hello = json!({ "t": "hello", "protocol": PROTOCOL_VERSION, "token": scene.tokens[slug] });
    socket.send(Message::text(hello.to_string())).await.unwrap();
    let ready = next_frame(&mut socket).await;
    assert_eq!(ready["t"], "ready", "the sync socket of {slug} at its own host: {ready}");
    socket
}

/// A sync socket of one org with the subscription `s1` to the notes, and the last commit seq that it got: the seq of its
/// snapshot, then the seq of each `commit` frame that the test read. A session drops each commit at or below the last
/// one that it sent, so a leaked commit can be seen only when its seq is above this value.
pub(crate) struct Watch {
    slug: &'static str,
    socket: Socket,
    seq: u64,
}

impl Watch {
    /// The next text frame; a `commit` frame moves `seq`.
    async fn next(&mut self) -> Value {
        let frame = next_frame(&mut self.socket).await;
        if frame["t"] == "commit" {
            self.seq = frame["seq"].as_u64().unwrap_or_else(|| panic!("a commit frame has a seq: {frame}"));
        }
        frame
    }

    /// Reads frames until the row `id` and the `commit` after it. A frame that names one of `foreign` fails at once.
    async fn until_row(&mut self, id: &str, foreign: &BTreeSet<String>) {
        let mut seen = false;
        loop {
            let frame = self.next().await;
            let text = frame.to_string();
            let leaked: Vec<&String> = foreign.iter().filter(|other| text.contains(other.as_str())).collect();
            assert!(leaked.is_empty(), "the sync socket of {} got rows of another org {leaked:?}: {frame}", self.slug);
            seen |= text.contains(id);
            if seen && frame["t"] == "commit" {
                return;
            }
        }
    }
}

/// A sync socket of `slug` with the subscription `s1` to the notes, and the ids of its snapshot but the seed note (at
/// most one row with the title [`SEED_TITLE`]).
pub(crate) async fn watch(scene: &Scene, slug: &'static str) -> (Watch, BTreeSet<String>) {
    let mut socket = sync_socket(scene, slug).await;
    socket.send(Message::text(json!({ "t": "sub", "id": "s1", "collection": "demo/notes", "where": null }).to_string())).await.unwrap();
    loop {
        let frame = next_frame(&mut socket).await;
        if frame["t"] == "snapshot" {
            let rows = frame["rows"].as_array().unwrap_or_else(|| panic!("a snapshot has rows: {frame}"));
            let seed = rows.iter().filter(|row| row["title"] == SEED_TITLE).count();
            assert!(seed <= 1, "{slug} has at most the one seed note: {frame}");
            let ids = rows.iter().filter(|row| row["title"] != SEED_TITLE).map(|row| row["id"].as_str().unwrap().to_string()).collect();
            let seq = frame["seq"].as_u64().unwrap_or_else(|| panic!("a snapshot has a seq: {frame}"));
            return (Watch { slug, socket, seq }, ids);
        }
        assert_ne!(frame["t"], "error", "the subscription of {slug}: {frame}");
    }
}

/// The shard that serves `slug` now.
pub(crate) fn handle_of(world: &World, slug: &str) -> ShardHandle {
    match world.lifecycle.route_state(slug) {
        RouteState::Open(handle) => *handle,
        other => panic!("{slug} is not open: {other:?}"),
    }
}

/// The shards of the scene: the three orgs of the shared plan share one shard, and the org of the plan `solo` is the
/// only org of another shard. Gives the shared shard and the solo shard.
fn placement_of(world: &World) -> (ShardHandle, ShardHandle) {
    let shared = handle_of(world, SHARED[0]);
    for slug in SHARED {
        assert_eq!(handle_of(world, slug).generation, shared.generation, "{slug} shares the shard of {}", SHARED[0]);
    }
    let solo = handle_of(world, SOLO);
    assert_ne!(solo.generation, shared.generation, "the org of the plan that does not share has a shard of its own");
    assert_eq!(world.placement.orgs_of(solo.generation), Some(BTreeSet::from([SOLO.to_string()])), "the solo shard holds one org");
    (shared, solo)
}

/// The `run/<shard>/<generation>/` directory of `handle` (ruling 42): in `Helper` mode 0710 with the router's group (and
/// set-group-id, as `uids::RUN_DIR_SLOT_MODE`), and (on Linux) the shard runs with `--supervisor-gid <gid> --supervisor-uid
/// <uid>`; in `Direct` mode 0700 with no such flag (the twin).
fn check_run_dir(world: &World, handle: &ShardHandle, mode: Mode) {
    use std::os::unix::fs::MetadataExt as _;
    let dir = world.root.join("run").join(&handle.name).join(handle.generation.to_string());
    // A literal, not the constant: a change of the constant must fail here.
    let want = if mode == Mode::Helper { 0o2710 } else { 0o700 };
    assert_eq!(crate::common::mode_of(&dir), want, "the mode of {}", dir.display());
    if mode == Mode::Helper {
        // With one uid this check cannot fail: the router's gid is the test's own gid, which each new directory gets
        // anyway. Its real twin, with another uid and group, is the root test RU6.
        assert_eq!(std::fs::metadata(&dir).unwrap().gid(), nix::unistd::getegid().as_raw(), "the group of {}", dir.display());
    }
    #[cfg(target_os = "linux")]
    {
        let (gid, uid) = (nix::unistd::getegid().as_raw().to_string(), nix::unistd::geteuid().as_raw().to_string());
        let args = args_of(handle.pid);
        let flags = args.windows(2).any(|pair| pair == ["--supervisor-gid", gid.as_str()])
            && args.windows(2).any(|pair| pair == ["--supervisor-uid", uid.as_str()]);
        assert_eq!(flags, mode == Mode::Helper, "the supervisor flags of the shard: {args:?}");
    }
}

/// The command line of the process `pid`.
#[cfg(target_os = "linux")]
fn args_of(pid: u32) -> Vec<String> {
    let bytes = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_else(|error| panic!("the command line of {pid}: {error}"));
    bytes.split(|byte| *byte == 0).filter(|part| !part.is_empty()).map(|part| String::from_utf8_lossy(part).into_owned()).collect()
}

/// E1, X3 (rulings 13 and 14): each org answers only at its own host, with its own rows. Each org writes a row at its
/// own host; a write with no `Host`, with a host of an unknown org and with a host outside the base domain reaches no
/// org. Then a sync socket of each org at its own host sees its own row and no row of another org, for each pair in
/// both directions, and no stray row.
async fn each_org_at_its_own_host(scene: &Scene, mode: Mode) {
    let world = &scene.world;
    let mut rows = BTreeMap::new();
    for slug in ORGS {
        rows.insert(slug, write_note(world, slug, &format!("r-{slug}")).await);
    }
    let strays = [(None, "x-nohost", 400), (Some("nosuch.example.test"), "x-unknown", 404), (Some("a1.other.test"), "x-foreign", 421)];
    for (host, name, status) in strays {
        assert_eq!(stray_note(world, host, name).await, status, "the write {name} with the host {host:?}");
    }
    let (shared, solo) = placement_of(world);
    check_run_dir(world, &shared, mode);
    check_run_dir(world, &solo, mode);
    let mut seen = BTreeMap::new();
    for slug in ORGS {
        seen.insert(slug, watch(scene, slug).await.1);
    }
    // The leak checks come before the twins, so that a row that went to the wrong org fails as a leak.
    for (index, one) in ORGS.iter().enumerate() {
        for other in &ORGS[index + 1..] {
            assert!(!seen[one].contains(&rows[other]), "{one} sees the row of {other}: {:?}", seen[one]);
            assert!(!seen[other].contains(&rows[one]), "{other} sees the row of {one}: {:?}", seen[other]);
        }
    }
    for slug in ORGS {
        for (_, name, _) in strays {
            assert!(!seen[slug].contains(&test_id(name)), "the write {name} reached {slug}: {:?}", seen[slug]);
        }
        assert_eq!(seen[slug], BTreeSet::from([rows[slug].clone()]), "{slug} sees exactly its own row at its own host");
    }
}

/// E1 and X3 over `Privileged::Direct`.
#[tokio::test]
async fn e1_each_org_answers_only_at_its_own_host_with_its_own_rows() {
    let scene = scene(Mode::Direct).await;
    each_org_at_its_own_host(&scene, Mode::Direct).await;
}

/// E2: a sync socket of each org gets only the commits of its own org. Before the row of an org, fillers bring the seq
/// of that org above the last seq of each other socket, so a commit that leaked to another socket would be sent, not
/// dropped. At the end, a probe of each org orders its socket: a leaked commit comes before the probe, and each frame up
/// to the probe is checked.
#[tokio::test]
async fn e2_a_sync_socket_gets_only_the_commits_of_its_own_org() {
    let scene = scene(Mode::Direct).await;
    let world = &scene.world;
    let mut watches = Vec::new();
    for slug in ORGS {
        watches.push(watch(&scene, slug).await.0);
    }
    let mut written: BTreeMap<&str, BTreeSet<String>> = ORGS.iter().map(|slug| (*slug, BTreeSet::new())).collect();
    let foreign_of = |written: &BTreeMap<&str, BTreeSet<String>>, slug: &str| -> BTreeSet<String> {
        written.iter().filter(|(other, _)| **other != slug).flat_map(|(_, ids)| ids.iter().cloned()).collect()
    };
    for index in 0..watches.len() {
        let slug = watches[index].slug;
        let top = watches.iter().filter(|other| other.slug != slug).map(|other| other.seq).max().unwrap_or_default();
        for filler in 0..top.saturating_sub(watches[index].seq) {
            written.get_mut(slug).unwrap().insert(write_note(world, slug, &format!("f-{slug}-{filler}")).await);
        }
        let id = write_note(world, slug, &format!("c-{slug}")).await;
        written.get_mut(slug).unwrap().insert(id.clone());
        let foreign = foreign_of(&written, slug);
        watches[index].until_row(&id, &foreign).await;
        assert!(watches[index].seq > top, "the commit of {slug} has a seq above each other socket: {} <= {top}", watches[index].seq);
    }
    // Each probe is written first; then each socket is read up to its own probe, and the probes of the other orgs are
    // foreign ids too.
    let mut probes = BTreeMap::new();
    for slug in ORGS {
        let probe = write_note(world, slug, &format!("p-{slug}")).await;
        written.get_mut(slug).unwrap().insert(probe.clone());
        probes.insert(slug, probe);
    }
    for watch in &mut watches {
        let foreign = foreign_of(&written, watch.slug);
        watch.until_row(&probes[watch.slug], &foreign).await;
    }
    drop(watches);
    stop_world(world).await;
}

/// E3: a kill of the shared shard leaves the org of its own process untouched (the same shard, and its open sync socket
/// answers), and the three orgs of the shared shard open again on a new shard with their rows. (The kill is an unclean
/// stop, so each of the three gets a new database id; its client gets a new access token with its refresh token.)
#[tokio::test]
async fn e3_a_kill_of_the_shared_shard_leaves_the_own_process_org() {
    let mut scene = scene(Mode::Direct).await;
    let world = &scene.world;
    let mut rows = BTreeMap::new();
    for slug in ORGS {
        rows.insert(slug, write_note(world, slug, &format!("r-{slug}")).await);
    }
    let shared = handle_of(world, SHARED[0]);
    let solo = handle_of(world, SOLO);
    assert_ne!(solo.generation, shared.generation, "the org of the plan that does not share has a shard of its own");
    let (mut solo_watch, _) = watch(&scene, SOLO).await;
    // The start time tells the solo shard from a new process with the same pid (`/proc`; another system has none).
    let solo_start = start_of(solo.pid);
    assert!(solo_start.is_some() || !cfg!(target_os = "linux"), "the start time of the solo shard");
    let mut events = world.lifecycle.events();
    nix::sys::signal::kill(nix::unistd::Pid::from_raw(i32::try_from(shared.pid).unwrap()), nix::sys::signal::Signal::SIGKILL).unwrap();
    let exit = tokio::time::timeout(HANG_GUARD, shared.ended()).await.expect("the shard ended");
    assert!(exit.crashed, "{exit:?}");
    let released = async {
        let mut left: BTreeSet<&str> = SHARED.into();
        while !left.is_empty() {
            if let LifeEvent::Released { slug, .. } = events.recv().await.unwrap() {
                left.remove(slug.as_str());
            }
        }
    };
    tokio::time::timeout(HANG_GUARD, released).await.expect("each org of the shard was released");

    let now = handle_of(world, SOLO);
    assert_eq!((now.generation, now.pid), (solo.generation, solo.pid), "the org of its own process keeps its shard");
    assert_eq!(start_of(now.pid), solo_start, "the solo shard is the same process");
    assert!(!now.has_ended());
    let solo_row = write_note(world, SOLO, "r2-s1").await;
    let foreign: BTreeSet<String> = rows.iter().filter(|(slug, _)| **slug != SOLO).map(|(_, id)| id.clone()).collect();
    solo_watch.until_row(&solo_row, &foreign).await;

    if let Some(back_off) = exit.back_off {
        world.clock.advance(back_off);
    }
    // An unclean stop gives each database a new id, and an access token names the id of its database (its audience):
    // a client gets a new access token with its refresh token, which the session row keeps.
    for slug in SHARED {
        let body = json!({ "refreshToken": scene.refresh[slug] });
        let (status, text) = scene.world.http(slug, "POST", "/api/auth/refresh", Some(&body)).await;
        assert_eq!(status, 200, "the refresh of {slug} after the reopen: {text}");
        let answer: Value = serde_json::from_str(&dechunk(&text)).unwrap_or_else(|_| panic!("the refresh answer of {slug}: {text}"));
        let token = answer["accessToken"].as_str().unwrap_or_else(|| panic!("an access token of {slug}: {answer}")).to_string();
        scene.tokens.insert(slug, token);
    }
    let world = &scene.world;
    for slug in SHARED {
        let ids = watch(&scene, slug).await.1;
        assert_eq!(ids, BTreeSet::from([rows[slug].clone()]), "{slug} opens again with exactly its own row");
    }
    let again = handle_of(world, SHARED[0]);
    assert_ne!(again.generation, shared.generation, "a new shard");
    for slug in SHARED {
        assert_eq!(handle_of(world, slug).generation, again.generation, "{slug} shares the new shard");
    }
    drop(solo_watch);
    stop_world(world).await;
}

/// E4 (Q7): an org with an operator package and an org without it share a shard and serve different routes.
#[tokio::test]
async fn e4_orgs_with_other_packages_share_a_shard_and_serve_other_routes() {
    use crate::org_ops::package_op;
    use ferrobase_router::admin::PackageCommand;

    let world = World::start(Mode::Direct).await;
    create_orgs(&world).await;
    let spec = world.spec("extra-1.0.0");
    world.run(package_op("a1", PackageCommand::Install, &[&spec])).await.unwrap();
    assert_eq!(world.hello("a1").await, "extra 1.0.0");
    write_note(&world, "a2", "r-a2").await;
    // The 404 of a2 comes from its shard: the `/api/{*rest}` answer of the shard's org is the JSON error `not_found` "no
    // route has this path" (`ferrobase-auth` http), and the router's 404 page of an org that does not exist is HTML.
    let (status, shard_404) = world.http("a2", "GET", "/api/extra/hello", None).await;
    assert_eq!(status, 404, "the org without the package has no such route: {shard_404}");
    let answer: Value = serde_json::from_str(&dechunk(&shard_404)).unwrap_or_else(|_| panic!("the 404 of a2 is JSON: {shard_404}"));
    assert_eq!(answer, json!({ "error": { "code": "not_found", "message": "no route has this path" } }), "the 404 of a2 is the shard's");
    let (status, router_404) = world.http("nosuch", "GET", "/api/extra/hello", None).await;
    assert_eq!(status, 404, "{router_404}");
    assert!(serde_json::from_str::<Value>(&dechunk(&router_404)).is_err(), "the router's 404 is not JSON: {router_404}");
    let (one, two) = (handle_of(&world, "a1"), handle_of(&world, "a2"));
    assert_eq!(one.generation, two.generation, "the two orgs share a shard");
    assert_ne!(world.build_key("a1").await, world.build_key("a2").await, "each org opens its own build");
    stop_world(&world).await;
}

/// The stop of the router in the test's process (`serve::stop`), which must end in its time with no shard and no org
/// left.
async fn stop_world(world: &World) {
    let stop = ferrobase_router::serve::stop(&world.front, None, &world.shards, &world.placement, &*world.timer);
    let stopped = tokio::time::timeout(HANG_GUARD, stop).await.expect("the stop ended");
    assert!(stopped.shards_left.is_empty() && stopped.orgs_left.is_empty(), "{stopped:?}");
}

/// Each process (but this one) whose command line names `root`.
#[cfg(target_os = "linux")]
fn processes_naming(root: &Path) -> Vec<String> {
    let own = std::process::id().to_string();
    let needle = root.as_os_str().as_encoded_bytes();
    let mut found = Vec::new();
    for entry in std::fs::read_dir("/proc").unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == own || !name.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        // A process can end during the scan.
        let Ok(cmdline) = std::fs::read(entry.path().join("cmdline")) else { continue };
        if cmdline.windows(needle.len()).any(|window| window == needle) {
            found.push(format!("{name}: {}", String::from_utf8_lossy(&cmdline).replace('\0', " ")));
        }
    }
    found
}

/// Each socket below `dir`, with no follow of a link.
#[cfg(target_os = "linux")]
fn sockets_below(dir: &Path) -> Vec<PathBuf> {
    use std::os::unix::fs::FileTypeExt as _;
    let mut found = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(at) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&at) else { continue };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                stack.push(entry.path());
            } else if kind.is_socket() {
                found.push(entry.path());
            }
        }
    }
    found.sort();
    found
}

/// What a stop must not leave below `run/` of `root`: each `run/<shard>/<generation>/` directory, and each pid file (of
/// a shard, and of a job in `run/jobs/`).
#[cfg(target_os = "linux")]
fn run_leftovers(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(shards) = std::fs::read_dir(root.join("run")) else { return found };
    for shard in shards.flatten() {
        let Ok(entries) = std::fs::read_dir(shard.path()) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() || path.extension().is_some_and(|ext| ext == "pid") {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

/// A shard of a router binary, from its pid file `run/<name>/<generation>.pid`.
#[cfg(target_os = "linux")]
#[derive(Debug)]
struct ShardRun {
    name: String,
    generation: String,
    pid: u32,
}

/// The shards of the router of `root` (their pid files; `run/jobs/` holds no shard).
#[cfg(target_os = "linux")]
fn shard_runs(root: &Path) -> Vec<ShardRun> {
    let mut found = Vec::new();
    for shard in std::fs::read_dir(root.join("run")).unwrap().flatten() {
        let name = shard.file_name().to_string_lossy().into_owned();
        if name == "jobs" {
            continue;
        }
        for entry in std::fs::read_dir(shard.path()).unwrap().flatten() {
            let file = entry.file_name().to_string_lossy().into_owned();
            let Some(generation) = file.strip_suffix(".pid") else { continue };
            let text = std::fs::read_to_string(entry.path()).unwrap();
            let pid = text.split_whitespace().next().and_then(|pid| pid.parse().ok()).unwrap_or_else(|| panic!("a pid file: {text}"));
            found.push(ShardRun { name: name.clone(), generation: generation.to_string(), pid });
        }
    }
    found
}

/// A real `ferrobase-router serve`, with `kill_on_drop`. Its stderr (the log) is read on a task to its end.
#[cfg(target_os = "linux")]
struct Router {
    child: tokio::process::Child,
    root: PathBuf,
    http: std::net::SocketAddr,
    /// The task that reads the log; [`Router::stop`] takes it.
    log: Option<tokio::task::JoinHandle<String>>,
    /// Each line of the log, as it comes.
    lines: tokio::sync::mpsc::UnboundedReceiver<String>,
    // The router writes nothing to stdout after its ready line; the pipe stays open until the end of the router.
    _stdout: tokio::io::BufReader<tokio::process::ChildStdout>,
}

#[cfg(target_os = "linux")]
impl Router {
    /// Starts the router of `root` and waits for its ready line. With `fd_nine` a shell starts it with descriptor 9 open
    /// on `/dev/null` with no close-on-exec (X1, checklist 41): a launcher that passes one.
    async fn start(root: &Path, fd_nine: bool) -> Router {
        Router::start_with(root, fd_nine, &[]).await
    }

    /// As [`Router::start`], with the more variables `env` in the environment of the router.
    async fn start_with(root: &Path, fd_nine: bool, env: &[(&str, &Path)]) -> Router {
        use tokio::io::AsyncBufReadExt as _;
        let bin = env!("CARGO_BIN_EXE_ferrobase-router");
        let mut command = if fd_nine {
            let mut command = tokio::process::Command::new("/bin/sh");
            command.arg("-c").arg(r#"exec 9</dev/null; exec "$0" "$@""#).arg(bin);
            command
        } else {
            tokio::process::Command::new(bin)
        };
        command
            .args(["serve", "--root"])
            .arg(root)
            .env("RUST_LOG", "info")
            .envs(env.iter().copied())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let mut child = command.spawn().unwrap();
        let mut stderr = tokio::io::BufReader::new(child.stderr.take().unwrap());
        let (sender, lines) = tokio::sync::mpsc::unbounded_channel();
        let log = ferrobase_spawn::spawn(async move {
            let mut text = String::new();
            let mut line = String::new();
            // An error of the read ends the log as its end does.
            while stderr.read_line(&mut line).await.is_ok_and(|read| read > 0) {
                let _ = sender.send(line.clone());
                text.push_str(&line);
                line.clear();
            }
            text
        });
        let mut stdout = tokio::io::BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        tokio::time::timeout(HANG_GUARD, stdout.read_line(&mut line)).await.expect("a ready line").unwrap();
        let ready: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("the ready line of the router: {line:?}"));
        assert_eq!(ready["event"], "ready", "{ready}");
        let http = ready["httpAddress"].as_str().unwrap().parse().unwrap();
        Router { child, root: root.to_path_buf(), http, log: Some(log), lines, _stdout: stdout }
    }

    /// Waits for the first line of the log from now on that holds each of `parts`.
    async fn wait_log(&mut self, parts: &[&str]) {
        let wait = async {
            while let Some(line) = self.lines.recv().await {
                if parts.iter().all(|part| line.contains(part)) {
                    return;
                }
            }
            panic!("the log of the router ended with no line of {parts:?}");
        };
        tokio::time::timeout(HANG_GUARD, wait).await.unwrap_or_else(|_| panic!("a line of {parts:?}"));
    }

    /// Reads the log until each set of `wanted` had a line that holds each of its parts, in any order.
    async fn wait_logs(&mut self, mut wanted: Vec<Vec<String>>) {
        let wait = async {
            while !wanted.is_empty() {
                let line = self.lines.recv().await.unwrap_or_else(|| panic!("the log of the router ended with no line of {wanted:?}"));
                wanted.retain(|parts| !parts.iter().all(|part| line.contains(part.as_str())));
            }
        };
        let ended = tokio::time::timeout(HANG_GUARD, wait).await;
        assert!(ended.is_ok(), "no line of {wanted:?}");
    }

    /// The pid of the router.
    fn pid(&self) -> u32 {
        self.child.id().unwrap()
    }

    /// `method path` of `slug` with the JSON `body`, over TCP on loopback: the status and the body.
    async fn http(&self, slug: &str, method: &str, path: &str, body: &Value) -> (u16, String) {
        let stream = tokio::net::TcpStream::connect(self.http).await.unwrap();
        exchange(stream, &request(Some(&format!("{slug}.example.test")), method, path, body)).await
    }

    /// Runs the CLI of the operator with `args` on the root of the router, which must pass, and gives its JSON answer.
    async fn cli(&self, args: &[&str]) -> Value {
        let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_ferrobase-router"))
            .arg("--root")
            .arg(&self.root)
            .args(args)
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output();
        let output = tokio::time::timeout(HANG_GUARD, output).await.expect("the CLI ended").unwrap();
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("the answer of {args:?}: {output:?}"))
    }

    /// Sends SIGTERM and waits for the end: the exit status and the log.
    async fn stop(&mut self) -> (std::process::ExitStatus, String) {
        let pid = nix::unistd::Pid::from_raw(i32::try_from(self.pid()).unwrap());
        nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGTERM).unwrap();
        let status = tokio::time::timeout(HANG_GUARD, self.child.wait()).await.expect("the router ended").unwrap();
        let log = self.log.take().expect("one stop");
        let log = tokio::time::timeout(HANG_GUARD, log).await.expect("the log ended").unwrap();
        (status, log)
    }
}

/// The clean-up of a router child on each path (ruling 57; a test that fails leaves its children too): `kill_on_drop`
/// kills only the router, and each shard and each job leads a process group of its own. So the drop kills the router,
/// then each process of a pid file below `run/` (`run/<shard>/<generation>.pid` and `run/jobs/<pid>.pid`) that still
/// has the start time of its file, with its group, and waits for their end: a poll of `/proc` with `HANG_GUARD` as its
/// bound, with no panic (a panic in a drop during a panic ends the process). A window stays between the start-time check
/// and the kill: a process can end and its pid can go to a new process in it. The test accepts that window. A pidfd
/// would close it, but `nix` 0.30 has no pidfd call, and the tests add no new dependency for it.
#[cfg(target_os = "linux")]
impl Drop for Router {
    fn drop(&mut self) {
        use nix::{
            sys::signal::{Signal, kill, killpg},
            unistd::Pid,
        };
        let _ = self.child.start_kill();
        let mut stack = vec![self.root.join("run")];
        let mut killed = Vec::new();
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else { continue };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                if path.extension().is_none_or(|ext| ext != "pid") {
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap_or_default();
                let mut parts = text.split_whitespace();
                let pid = parts.next().and_then(|pid| pid.parse::<u32>().ok());
                let start = parts.next().and_then(|start| start.parse::<u64>().ok());
                let Some(pid) = pid.filter(|pid| *pid > 1) else { continue };
                if start.is_some() && !crate::org_ops::gone(pid, start) {
                    let raw = Pid::from_raw(i32::try_from(pid).unwrap_or(i32::MAX));
                    let _ = killpg(raw, Signal::SIGKILL);
                    let _ = kill(raw, Signal::SIGKILL);
                    killed.push((pid, start));
                }
            }
        }
        let since = std::time::Instant::now();
        while killed.iter().any(|(pid, start)| !crate::org_ops::gone(*pid, *start)) && since.elapsed() < HANG_GUARD {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

/// A root that a `World` made, with the four orgs of the scene and their first builds, and no shard left: the root of
/// a router binary. Gives the parent directory, the root and the spec of the package `extra-1.0.0`.
#[cfg(target_os = "linux")]
fn binary_root() -> (std::sync::Arc<tempfile::TempDir>, PathBuf, String) {
    let parent = std::sync::Arc::new(crate::common::private_dir());
    let root = parent.path().join("root");
    let first = crate::org_ops::runtime();
    let spec = first.block_on(async {
        let world = World::start_in(Mode::Direct, std::sync::Arc::clone(&parent), true).await;
        create_orgs(&world).await;
        let spec = world.spec("extra-1.0.0");
        stop_world(&world).await;
        spec
    });
    drop(first);
    (parent, root, spec)
}

/// E5, X2: the stop of the router binary (SIGTERM) leaves no process, no socket, no `run/<shard>/<generation>/`
/// directory and no pid file below `run/`. Before it, a package operation ran its job to its end (the job has a pid
/// file while it runs, ruling R-9-2), and two shards run with their sockets.
#[cfg(target_os = "linux")]
#[test]
fn e5_the_stop_of_the_router_leaves_no_process_no_socket_and_no_run_directory() {
    let (_parent, root, spec) = binary_root();
    let runtime = crate::org_ops::runtime();
    runtime.block_on(async {
        let mut router = Router::start(&root, false).await;
        router.cli(&["org", "package", "a1", "install", &spec]).await;
        assert_eq!(router.http("a1", "GET", "/api/extra/hello", &Value::Null).await, (200, "extra 1.0.0".to_string()));
        for slug in ["a2", SOLO] {
            let (status, text) = router.http(slug, "POST", "/api/demo/note", &note(&format!("r-{slug}"))).await;
            assert_eq!(status, 200, "{slug}: {text}");
        }
        let shards = shard_runs(&root);
        assert_eq!(shards.len(), 2, "the shared shard and the solo shard: {shards:?}");
        for shard in &shards {
            let dir = root.join("run").join(&shard.name).join(&shard.generation);
            assert!(dir.is_dir(), "{} is there while the shard runs", dir.display());
        }
        assert!(!sockets_below(&root).is_empty(), "the router and its shards have sockets while they run");
        assert!(!processes_naming(&root).is_empty(), "the shards run");

        let (status, log) = router.stop().await;
        assert!(status.success(), "the router ended with {status}: {log}");
        assert_eq!(processes_naming(&root), Vec::<String>::new(), "no process is left: {log}");
        assert_eq!(sockets_below(&root), Vec::<PathBuf>::new(), "no socket is left");
        assert_eq!(run_leftovers(&root), Vec::<PathBuf>::new(), "no run directory and no pid file is left");
    });
}

/// E5, a job in flight (ruling R-9-2): the router gets SIGTERM while a package command runs that ignores SIGTERM. The
/// stop leaves the pid file of the job, its open operation and its copy (by design); the next start of the router reaps
/// the job and restores the operation before its ready line. After it, no pid file is below `run/`, the store has no
/// open operation, and no copy (also no `.part` copy) is below `control/deploy/a1/`.
#[cfg(target_os = "linux")]
#[test]
fn e5_a_job_at_sigterm_is_reaped_and_restored_at_the_next_start() {
    use tokio::io::AsyncBufReadExt as _;

    let (parent, root, spec) = binary_root();
    let gates = parent.path().join("gates");
    let deploy = root.join("control/deploy/a1");
    let entries = |dir: &Path| -> Vec<PathBuf> {
        let mut found: Vec<PathBuf> = std::fs::read_dir(dir).map_or_default(|names| names.flatten().map(|entry| entry.path()).collect());
        found.sort();
        found
    };
    let runtime = crate::org_ops::runtime();
    runtime.block_on(async {
        std::fs::write(gates.join("hang-package"), "").unwrap();
        let started = crate::org_ops::fifo(&gates.join("package-started"));
        let mut started = tokio::io::BufReader::new(tokio::net::unix::pipe::Receiver::from_file(started).unwrap());
        let mut router = Router::start(&root, false).await;
        let mut cli = tokio::process::Command::new(env!("CARGO_BIN_EXE_ferrobase-router"))
            .arg("--root")
            .arg(&root)
            .args(["org", "package", "a1", "install", &spec])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut line = String::new();
        tokio::time::timeout(HANG_GUARD, started.read_line(&mut line)).await.expect("the command started").unwrap();
        let job: u32 = line.trim().parse().unwrap();
        let _clean_up = crate::org_ops::KillAtDrop(job, start_of(job));
        // The command can start before the router writes its pid file: the router logs the file.
        router.wait_log(&["a job started", &job.to_string()]).await;
        let pid_file = root.join("run/jobs").join(format!("{job}.pid"));
        assert!(pid_file.is_file(), "the job has its pid file while it runs");
        assert!(!entries(&deploy).is_empty(), "the operation has its copy while the job runs");

        let (status, log) = router.stop().await;
        assert!(status.success(), "the router ended with {status}: {log}");
        tokio::time::timeout(HANG_GUARD, cli.wait()).await.expect("the CLI ended").unwrap();
        assert!(pid_file.is_file(), "the stop leaves the pid file of the job (R-9-2)");
        std::fs::remove_file(gates.join("hang-package")).unwrap();

        // The ready line comes after the reap and the restore of the cut operation.
        let mut router = Router::start(&root, false).await;
        assert_eq!(run_leftovers(&root), Vec::<PathBuf>::new(), "no pid file is left below run/");
        assert_eq!(entries(&deploy), Vec::<PathBuf>::new(), "no copy and no .part copy is left");
        let (status, log) = router.stop().await;
        assert!(status.success(), "the router ended with {status}: {log}");
        let store = ferrobase_router::store::Store::open_file(&root.join(ferrobase_router::store::STORE_FILE)).unwrap();
        assert!(store.open_operations().await.unwrap().is_empty(), "no operation is open");
    });
}

/// The descriptors above 2 of the process `pid`: the number, the target of the link, and true when it has
/// close-on-exec (the `flags` of `/proc/<pid>/fdinfo/<fd>`, in octal).
#[cfg(target_os = "linux")]
fn descriptors(pid: u32) -> BTreeMap<u32, (String, bool)> {
    const CLOSE_ON_EXEC: u32 = 0o2_000_000;
    let mut found = BTreeMap::new();
    for entry in std::fs::read_dir(format!("/proc/{pid}/fd")).unwrap().flatten() {
        let Ok(fd) = entry.file_name().to_string_lossy().parse::<u32>() else { continue };
        if fd <= 2 {
            continue;
        }
        // A descriptor can close during the scan.
        let Ok(target) = std::fs::read_link(entry.path()) else { continue };
        let Ok(info) = std::fs::read_to_string(format!("/proc/{pid}/fdinfo/{fd}")) else { continue };
        let flags = info.lines().find_map(|line| line.strip_prefix("flags:")).and_then(|flags| u32::from_str_radix(flags.trim(), 8).ok());
        let flags = flags.unwrap_or_else(|| panic!("the flags of {pid}/{fd}: {info}"));
        found.insert(fd, (target.to_string_lossy().into_owned(), flags & CLOSE_ON_EXEC != 0));
    }
    found
}

/// X1 (checklist 41, ruling R-6-D1b): a launcher passes the router binary descriptor 9 with no close-on-exec; the
/// router keeps it (it closes nothing that it inherited), and its real shard holds no descriptor that the router
/// inherited and none of the router's control directory: only its own.
#[cfg(target_os = "linux")]
#[test]
fn x1_a_shard_of_the_router_binary_holds_no_inherited_descriptor() {
    let (_parent, root, _) = binary_root();
    let runtime = crate::org_ops::runtime();
    runtime.block_on(async {
        let mut router = Router::start(&root, true).await;
        let (status, text) = router.http("a1", "POST", "/api/demo/note", &note("r-a1")).await;
        assert_eq!(status, 200, "{text}");
        let shards = shard_runs(&root);
        let [shard] = shards.as_slice() else { panic!("one shard runs: {shards:?}") };

        let router_fds = descriptors(router.pid());
        assert_eq!(router_fds.get(&9), Some(&("/dev/null".to_string(), false)), "the router inherited fd 9: {router_fds:?}");
        let shard_fds = descriptors(shard.pid);
        assert_ne!(shard_fds.get(&9), Some(&("/dev/null".to_string(), false)), "the shard holds the inherited fd 9: {shard_fds:?}");
        // A descriptor that the shard opened itself has close-on-exec (Rust and tokio open each so); one that it
        // inherited with no close-on-exec keeps that flag. That covers the router's `control/` too: a descriptor of the
        // router below `control/` that has close-on-exec cannot reach a shard (the exec closes it), and one without the
        // flag is in this list.
        let foreign: Vec<_> = shard_fds.iter().filter(|(_, (_, cloexec))| !cloexec).collect();
        assert!(foreign.is_empty(), "the shard holds {foreign:?}, not its own (shard {shard_fds:?}, router {router_fds:?})");

        let (status, log) = router.stop().await;
        assert!(status.success(), "the router ended with {status}: {log}");
    });
}

/// The ports on which the process `pid` listens with TCP over IPv4: its sockets (`/proc/<pid>/fd`) that
/// `/proc/net/tcp` has in the state `LISTEN`. The router binds port 0 and names only its web address.
#[cfg(target_os = "linux")]
fn listening_ports(pid: u32) -> BTreeSet<u16> {
    let inodes: BTreeSet<String> = descriptors(pid)
        .into_values()
        .filter_map(|(target, _)| target.strip_prefix("socket:[")?.strip_suffix(']').map(str::to_string))
        .collect();
    let table = std::fs::read_to_string("/proc/net/tcp").unwrap();
    table
        .lines()
        .skip(1)
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let (_, port) = fields.get(1)?.split_once(':')?;
            (*fields.get(3)? == "0A" && inodes.contains(*fields.get(9)?)).then(|| u16::from_str_radix(port, 16).unwrap())
        })
        .collect()
}

/// A TLS connection to `address` with the server name `name`, which trusts only `root`: the handshake passes only with
/// a certificate of `name` that `root` issued.
#[cfg(target_os = "linux")]
async fn tls_to(
    address: std::net::SocketAddr,
    name: &str,
    root: &rustls_pki_types::CertificateDer<'static>,
) -> tokio_rustls::client::TlsStream<tokio::net::TcpStream> {
    let mut roots = rustls::RootCertStore::empty();
    roots.add(root.clone()).unwrap();
    let config = rustls::ClientConfig::builder_with_provider(ferrobase_tls::provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let tcp = tokio::net::TcpStream::connect(address).await.unwrap();
    let server_name = rustls_pki_types::ServerName::try_from(name.to_string()).unwrap();
    let handshake = tokio_rustls::TlsConnector::from(std::sync::Arc::new(config)).connect(server_name, tcp);
    let stream = tokio::time::timeout(HANG_GUARD, handshake).await.expect("the handshake ended");
    stream.unwrap_or_else(|error| panic!("the handshake with {name}: {error}"))
}

/// A connection of the implicit mail port for `slug`, to the listener `fbfrontprobe.imaps` of its shard: `WHO` shows
/// TLS that the front ended with the server name of the org, and `PEER` the address of the client.
#[cfg(target_os = "linux")]
async fn mail_reaches_the_listener(address: std::net::SocketAddr, slug: &str, root: &rustls_pki_types::CertificateDer<'static>) {
    let name = format!("{slug}.example.test");
    let mut stream = tls_to(address, &name, root).await;
    let client = stream.get_ref().0.local_addr().unwrap();
    let dialog = async {
        stream.write_all(b"WHO\r\nPEER\r\nQUIT\r\n").await.unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await.unwrap();
        answer
    };
    let answer = tokio::time::timeout(HANG_GUARD, dialog).await.expect("the listener answered");
    assert_eq!(answer, format!("front {name}\r\n{client}\r\n221 bye\r\n"), "the listener of {slug}");
}

/// A write of the note `name` of `slug` over TLS at its own host: the status and the body.
#[cfg(target_os = "linux")]
async fn https_note(
    address: std::net::SocketAddr,
    slug: &str,
    name: &str,
    root: &rustls_pki_types::CertificateDer<'static>,
) -> (u16, String) {
    let host = format!("{slug}.example.test");
    let stream = tls_to(address, &host, root).await;
    exchange(stream, &request(Some(&host), "POST", "/api/demo/note", &note(name))).await
}

/// The name of the one shard of `shard list` that holds `slug`.
#[cfg(target_os = "linux")]
fn shard_of(list: &Value, slug: &str) -> String {
    let holds = |shard: &&Value| shard["orgs"].as_array().is_some_and(|orgs| orgs.iter().any(|org| org == slug));
    let found: Vec<&Value> = list["shards"].as_array().expect("a list of shards").iter().filter(holds).collect();
    let [shard] = found.as_slice() else { panic!("one shard holds {slug}: {list}") };
    shard["name"].as_str().expect("a name").to_string()
}

/// E10 (plan 9-3, Task 12): the binaries. A router in `acme` mode against the test ACME server gets a certificate for
/// each name, serves two orgs over TLS, splices an implicit mail connection to the listener of a Rust package in the
/// shard of its org, moves one org to another shard, and serves that org there with the rows that it had.
///
/// The router reads the roots of the system for its ACME client, so its environment names the root of the test
/// directory as `SSL_CERT_FILE`. A validation of a name with no route waits, so the routes come after the ready line.
#[cfg(target_os = "linux")]
#[test]
fn e10_tls_mail_move() {
    use std::io::Write as _;

    let parent = std::sync::Arc::new(crate::common::private_dir());
    let root = parent.path().join("root");
    let first = crate::org_ops::runtime();
    first.block_on(async {
        let world = World::start_in(Mode::Direct, std::sync::Arc::clone(&parent), true).await;
        // The app of this test has the Rust package with the implicit TLS listener `imaps`.
        std::fs::write(parent.path().join("fixture/app/package.json"), r#"{"ferrobase":{"packages":["fbfrontprobe"]}}"#).unwrap();
        for slug in ["a1", "a2"] {
            world.create(slug, "basic").await;
        }
        stop_world(&world).await;
    });
    drop(first);

    let runtime = crate::org_ops::runtime();
    runtime.block_on(async {
        let acme = ferrobase_tls::test_acme::AcmeServer::start(std::sync::Arc::new(ferrobase_data::SystemClock)).await;
        let trusted = parent.path().join("acme-directory.pem");
        std::fs::write(&trusted, acme.directory_root_pem()).unwrap();
        let tables = format!(
            "\n[router.tls]\nmode = \"acme\"\ndirectory = \"{}\"\n\n\
             [[router.mail.ports]]\nbind = \"127.0.0.1:0\"\nkind = \"implicit\"\nlistener = \"fbfrontprobe.imaps\"\n",
            acme.directory_url()
        );
        let mut settings = std::fs::OpenOptions::new().append(true).open(root.join("router.toml")).unwrap();
        settings.write_all(tables.as_bytes()).unwrap();

        let mut router = Router::start_with(&root, false, &[("SSL_CERT_FILE", &trusted)]).await;
        let web = router.http;
        let ports = listening_ports(router.pid());
        let mail_ports: Vec<u16> = ports.iter().copied().filter(|port| *port != web.port()).collect();
        let [mail_port] = mail_ports.as_slice() else { panic!("one mail port beside {web}: {ports:?}") };
        let mail = std::net::SocketAddr::new(web.ip(), *mail_port);
        let names = ["example.test", "www.example.test", "a1.example.test", "a2.example.test"];
        for name in names {
            acme.route(name, Some(web), None);
        }
        router.wait_logs(names.iter().map(|name| vec!["tls_renewed".to_string(), format!("name=\"{name}\"")]).collect()).await;
        let issuer = acme.issuing_root();

        for slug in ["a1", "a2"] {
            let (status, text) = https_note(web, slug, &format!("before-{slug}"), &issuer).await;
            assert_eq!(status, 200, "{slug} over TLS: {text}");
        }
        mail_reaches_the_listener(mail, "a1", &issuer).await;

        let before = router.cli(&["shard", "list"]).await;
        assert_eq!(shard_of(&before, "a1"), shard_of(&before, "a2"), "the two orgs share a shard: {before}");
        let moved = router.cli(&["org", "move", "a1"]).await;
        assert_eq!(moved["move"], json!({ "outcome": "done" }), "{moved}");
        let after = router.cli(&["shard", "list"]).await;
        assert_ne!(shard_of(&after, "a1"), shard_of(&before, "a1"), "a1 is in another shard: {after}");
        assert_eq!(shard_of(&after, "a2"), shard_of(&before, "a2"), "a2 stays: {after}");

        // The row of before the move is there (the same id again is refused), and a new row is written.
        let (status, text) = https_note(web, "a1", "before-a1", &issuer).await;
        assert_eq!(status, 409, "the row of before the move is in a1: {text}");
        let (status, text) = https_note(web, "a1", "after-a1", &issuer).await;
        assert_eq!(status, 200, "a write of a1 after the move: {text}");
        mail_reaches_the_listener(mail, "a1", &issuer).await;

        let (status, log) = router.stop().await;
        assert!(status.success(), "the router ended with {status}: {log}");
        assert_eq!(processes_naming(&root), Vec::<String>::new(), "no process is left: {log}");
    });
}

/// E6: E1 and E5 again with `Privileged::Helper` over the in-process helper of ruling 41: the run directories are 0710
/// with the router's group and the shards have the supervisor flags (ruling 42; one uid, so the cross-uid case stays
/// with the root tests). The stop is `serve::stop` of the router's parts; the helper of the test outlives it (in
/// production systemd stops it), so its own socket stays.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn e6_e1_and_e5_over_the_root_helper() {
    let scene = scene(Mode::Helper).await;
    each_org_at_its_own_host(&scene, Mode::Helper).await;
    let world = &scene.world;
    // A package job runs before the stop, so the check of `run/` below covers the jobs in `Helper` mode too. In this mode
    // the router writes no job pid file (`jobs.rs`, ruling 40: the helper ends each child of its session when the router
    // dies), so while a held job runs, `run/jobs/` has no file. A kill ends the held job; then an install passes.
    let spec = world.spec("extra-1.0.0");
    let install = || crate::org_ops::package_op("a1", ferrobase_router::admin::PackageCommand::Install, &[&spec]);
    std::fs::write(world.gates.join("hang-package"), "").unwrap();
    let started = crate::org_ops::fifo(&world.gates.join("package-started"));
    let mut started = tokio::io::BufReader::new(tokio::net::unix::pipe::Receiver::from_file(started).unwrap());
    let held = world.run(install());
    tokio::pin!(held);
    let mut line = String::new();
    tokio::select! {
        ended = &mut held => panic!("the held job ended: {ended:?}"),
        read = tokio::time::timeout(HANG_GUARD, tokio::io::AsyncBufReadExt::read_line(&mut started, &mut line)) => {
            read.expect("the job started").unwrap();
        }
    }
    let job: u32 = line.trim().parse().unwrap();
    let job_start = start_of(job);
    let clean_up = crate::org_ops::KillAtDrop(job, job_start);
    assert!(!crate::org_ops::gone(job, job_start), "the held job runs");
    let job_files: Vec<PathBuf> =
        std::fs::read_dir(world.root.join("run/jobs")).map_or_default(|names| names.flatten().map(|entry| entry.path()).collect());
    assert_eq!(job_files, Vec::<PathBuf>::new(), "Helper mode writes no job pid file");
    // The test ends the held job with SIGKILL (the drop of its guard), not with the time limit: the router arms the
    // limit after the helper's answer to the spawn, so a move of the clock can come before it.
    drop(clean_up);
    let failed = tokio::time::timeout(HANG_GUARD, held).await.expect("the held operation ended").unwrap_err();
    assert!(failed.message.contains("command"), "{failed}");
    std::fs::remove_file(world.gates.join("hang-package")).unwrap();
    world.run(install()).await.unwrap();
    assert_eq!(world.hello("a1").await, "extra 1.0.0");
    let (shared, solo) = placement_of(world);
    let pids = [(shared.pid, start_of(shared.pid)), (solo.pid, start_of(solo.pid))];
    stop_world(world).await;
    for (pid, start) in pids {
        assert!(crate::org_ops::gone(pid, start), "the shard {pid} is gone");
    }
    assert_eq!(processes_naming(&world.root), Vec::<String>::new(), "no process is left");
    let helper = world.root.join("helper");
    let sockets: Vec<PathBuf> = sockets_below(&world.root).into_iter().filter(|socket| !socket.starts_with(&helper)).collect();
    assert_eq!(sockets, Vec::<PathBuf>::new(), "no socket of the router or of a shard is left");
    assert_eq!(run_leftovers(&world.root), Vec::<PathBuf>::new(), "no run directory and no pid file is left");
}

/// B7 (Linux): the resident memory and the threads of a shard with one org, then with two, and the time of one walk of
/// `give` of the org tree. Run it on brokkr with `--ignored --nocapture`.
#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "B7: it prints numbers; run it with --ignored --nocapture"]
async fn e2e_numbers() {
    use ferrobase_router::uids::{GiveTarget, Owner};

    let world = World::start(Mode::Direct).await;
    let status = |pid: u32| {
        let text = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
        let field = |name: &str| text.lines().find_map(|line| line.strip_prefix(name)).map_or_default(str::trim).to_string();
        format!("VmRSS {}, VmHWM {}, Threads {}", field("VmRSS:"), field("VmHWM:"), field("Threads:"))
    };
    world.create("acme", "basic").await;
    write_note(&world, "acme", "r-acme").await;
    let shard = handle_of(&world, "acme");
    println!("B7 shard with one org: {}", status(shard.pid));
    world.create("beta", "basic").await;
    write_note(&world, "beta", "r-beta").await;
    assert_eq!(handle_of(&world, "beta").generation, shard.generation);
    println!("B7 shard with two orgs: {}", status(shard.pid));
    assert!(tokio::time::timeout(HANG_GUARD, world.lifecycle.close("acme")).await.expect("the close ended").unwrap());
    let started = std::time::Instant::now();
    let plan = world.privileged.give(GiveTarget::Org("acme".into()), Owner::Router).await.unwrap();
    println!("B7 one walk of give of orgs/acme (Direct): {:?} for {} entries", started.elapsed(), plan.entries);
    stop_world(&world).await;
}
