//! The limits of the server (spec section 10), over a real WebSocket, with small test values: the size of
//! a frame, the connections, the rate of messages, the idle time, the slow client and the origins.
use std::time::{Duration, Instant};

use ferrobase_data::UserId;
use ferrobase_sync::{
    auth::{CLOSE_AUTH, CLOSE_SESSION_ENDED, Sockets},
    limits::{AllowedOrigin, HubConfig, Limits, MAX_SEARCH_SUBSCRIPTIONS, OriginError, PRE_HELLO_TIMEOUT},
    protocol::MAX_ID_BYTES,
    server::{CLOSE_FRAME_TOO_LARGE, CLOSE_IDLE, CLOSE_TRY_AGAIN, CLOSE_UNSUPPORTED_PROTOCOL},
    test_support::{Client, TestAuthenticator, TestServer, start_with_config, test_id},
};
use serde_json::{Value, json};

const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "notes": {
            "fields": { "title": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": null, "delete": null }
        }
    }
}"#;

/// The token of the test user `name` ([`TestAuthenticator::token`]).
fn token(name: &str) -> String {
    TestAuthenticator::token(&test_id(name))
}

fn config(limits: Limits) -> HubConfig {
    HubConfig { limits, ..HubConfig::default() }
}

async fn serve(limits: Limits) -> TestServer {
    start_with_config(SCHEMA, config(limits)).await
}

/// A `sub` of a collection that does not exist: the cheapest message that gets an answer.
fn bad_sub(id: &str) -> Value {
    json!({"t": "sub", "id": id, "collection": "notes/nothing", "where": null})
}

/// Waits (for an event, with a limit) until `done` is true.
async fn until(what: &str, mut done: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what}"));
}

// ---- origins ----

#[test]
fn an_origin_parses_to_a_scheme_a_host_and_a_port_and_nothing_else() {
    for good in
        ["https://app.example.com", "http://localhost:4200", "https://App.Example.COM:8443", "http://[::1]:3000", "http://127.0.0.1"]
    {
        assert!(AllowedOrigin::parse(good).is_ok(), "{good}");
    }
    for (bad, expected) in [
        ("https://app.example.com/", "form"),
        ("https://app.example.com/path", "form"),
        ("https://app.example.com?x=1", "form"),
        ("https://app.example.com#top", "form"),
        ("https://user@app.example.com", "form"),
        ("https://user:secret@app.example.com", "form"),
        ("https://*.example.com", "form"),
        ("*", "scheme"),
        ("app.example.com", "scheme"),
        ("ftp://app.example.com", "scheme"),
        ("https://", "host"),
        ("https://:8443", "host"),
        ("https://app.example.com:0", "port"),
        ("https://app.example.com:65536", "port"),
        ("https://app.example.com:abc", "port"),
        ("https://app.example.com:", "port"),
        ("https://app.example.com:+80", "form"),
    ] {
        let failure = AllowedOrigin::parse(bad).expect_err(bad);
        let kind = match failure {
            OriginError::Scheme(_) => "scheme",
            OriginError::Form(_) => "form",
            OriginError::Host(_) => "host",
            OriginError::Port(_) => "port",
            _ => "other",
        };
        assert_eq!(kind, expected, "{bad}: {failure}");
    }
}

#[test]
fn an_origin_matches_on_scheme_host_and_port_exactly() {
    let origin = AllowedOrigin::parse("https://app.example.com").unwrap();
    assert!(origin.matches("https://app.example.com"));
    assert!(origin.matches("https://APP.example.com"), "a host has no case");
    assert!(origin.matches("https://app.example.com:443"), "the default port of the scheme is no port");
    for other in [
        "https://app.example.com.evil.com",
        "https://evil.com",
        "http://app.example.com",
        "https://app.example.com:8443",
        "https://app.example.com/",
        "https://sub.app.example.com",
        "null",
        "",
        "*",
    ] {
        assert!(!origin.matches(other), "{other}");
    }
    assert!(AllowedOrigin::parse("https://app.example.com:443").unwrap().matches("https://app.example.com"));
    assert!(!AllowedOrigin::parse("https://app.example.com:8443").unwrap().matches("https://app.example.com"));
}

#[tokio::test]
async fn a_configured_origin_is_let_in_and_a_look_alike_is_not() {
    let config = HubConfig { allowed_origins: vec![AllowedOrigin::parse("https://app.example.com").unwrap()], ..HubConfig::default() };
    let server = start_with_config(SCHEMA, config).await;
    let status = |origin: Option<&str>| {
        let origin = origin.map(str::to_string);
        async move { Client::try_connect_raw(server.port, origin.as_deref()).await.map(|_| ()) }
    };
    assert_eq!(status(Some("https://app.example.com")).await, Ok(()));
    assert_eq!(status(Some("https://app.example.com.evil.com")).await, Err(403));
    assert_eq!(status(Some("http://app.example.com")).await, Err(403));
    assert_eq!(status(Some("https://app.example.com:8443")).await, Err(403));
    assert_eq!(status(Some("https://evil.example")).await, Err(403));
    assert_eq!(status(Some("null")).await, Err(403));
    // The local origins stay, and a request with no Origin header (a native app, a script) is let in, as before.
    assert_eq!(status(Some("http://localhost:4200")).await, Ok(()));
    assert_eq!(status(None).await, Ok(()));
}

/// With `local_origins` off (the sync socket of `ferrobase dev`), only the listed origins are let in: a loopback name
/// with another port is not.
#[tokio::test]
async fn with_no_local_origins_only_the_listed_origins_are_let_in() {
    let listed = ["http://localhost:4320", "http://10.0.2.2:4320"].map(|origin| AllowedOrigin::parse(origin).unwrap());
    let config = HubConfig { allowed_origins: listed.to_vec(), local_origins: false, ..HubConfig::default() };
    let server = start_with_config(SCHEMA, config).await;
    let status = |origin: Option<&str>| {
        let origin = origin.map(str::to_string);
        async move { Client::try_connect_raw(server.port, origin.as_deref()).await.map(|_| ()) }
    };
    assert_eq!(status(Some("http://localhost:4320")).await, Ok(()));
    assert_eq!(status(Some("http://10.0.2.2:4320")).await, Ok(()));
    for refused in ["http://localhost:4200", "http://127.0.0.1:4320", "http://[::1]:4320", "http://localhost"] {
        assert_eq!(status(Some(refused)).await, Err(403), "{refused}");
    }
    assert_eq!(status(None).await, Ok(()));
    assert!(HubConfig::default().local_origins, "the default keeps the local origins");
}

// ---- ready ----

#[test]
fn by_default_a_snapshot_has_at_most_10_000_rows_and_a_delta_10_000_entries() {
    let limits = Limits::default();
    assert_eq!((limits.snapshot_rows, limits.delta_entries), (10_000, 10_000));
    assert_eq!(limits.row_limits(), ferrobase_data::RowLimits::default());
}

#[test]
fn by_default_a_connection_holds_8_searches_and_a_search_reads_at_most_5_000_000_operations() {
    assert_eq!((MAX_SEARCH_SUBSCRIPTIONS, ferrobase_data::MAX_SEARCH_OPS), (8, 5_000_000));
    let limits = Limits::default();
    assert_eq!((limits.search_subscriptions, limits.search_ops), (MAX_SEARCH_SUBSCRIPTIONS, ferrobase_data::MAX_SEARCH_OPS));
}

#[tokio::test]
async fn ready_tells_the_limits_of_the_server() {
    let limits =
        Limits { max_frame_bytes: 4096, rate_per_second: 7, rate_burst: 30, snapshot_rows: 25, delta_entries: 25, ..Limits::default() };
    let config = HubConfig { limits, write_key_retention: Duration::from_secs(2 * 24 * 3600), ..HubConfig::default() };
    let server = start_with_config(SCHEMA, config).await;
    // The test server opens its database with the row limits of the hub.
    assert_eq!(server.database.row_limits(), ferrobase_data::RowLimits { snapshot_rows: 25, delta_entries: 25 });
    let (_client, ready) = Client::connect_resuming(server.port, &test_id("alice"), None).await;
    assert_eq!(
        ready["limits"],
        json!({
            "maxFrameBytes": 4096, "maxLimit": 1000, "maxSnapshotRows": 25, "maxSubscriptions": 100,
            "writeKeyRetentionSeconds": 172_800, "ratePerSecond": 7, "rateBurst": 30,
            "keyValues": 10_000, "keySetBytes": 1_048_576, "connectionKeyValues": 100_000,
            "callLimitMs": 30_000, "maxCallsInFlight": 16, "maxChannels": 64, "maxChannelBytes": 16_384,
            "maxDocuments": 32, "maxUpdateBytes": 262_144, "chunkBytes": 262_144, "chunkWindow": 8,
            "maxTransferBytes": 67_108_864, "yjsRatePerSecond": 100, "yjsRateBurst": 400
        }),
    );
}

/// Ruling 16 of g88 (owner answer Q11): `ready.limits.callLimitMs` tells the hub's `Limits::call_limit`, with no change
/// of the protocol version. Its default is the wall backstop of the default call limit of 10 s (30000, by the one rule
/// `ferrobase_data::call_backstop`), and a hub with another value tells that value. That the binary gives the hub
/// `--call-wall-limit-ms` is proved in `settings::the_ready_call_limit_of_serve_is_the_wall_backstop`. Mutation: the
/// default stays the CPU limit → 10000; `ready` tells a fixed value → not 12345.
#[tokio::test]
async fn ready_limits_call_limit_ms_tells_the_hub_limit_with_the_wall_backstop_as_default() {
    assert_eq!(ferrobase_sync::limits::CALL_LIMIT, ferrobase_data::call_backstop(Duration::from_secs(10)));
    let server = serve(Limits::default()).await;
    let (_client, ready) = Client::connect_resuming(server.port, &test_id("alice"), None).await;
    assert_eq!(ready["limits"]["callLimitMs"], 30_000, "{ready}");
    let server = serve(Limits { call_limit: Duration::from_millis(12_345), ..Limits::default() }).await;
    let (_client, ready) = Client::connect_resuming(server.port, &test_id("alice"), None).await;
    assert_eq!(ready["limits"]["callLimitMs"], 12_345, "{ready}");
}

#[tokio::test]
async fn ping_gets_pong_also_when_the_bucket_is_empty() {
    let server = serve(Limits { rate_per_second: 1, rate_burst: 2, ..Limits::default() }).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    for _ in 0..20 {
        client.send(json!({"t": "ping"})).await;
        assert_eq!(client.next().await, json!({"t": "pong"}));
    }
}

// ---- the size of a frame ----

#[tokio::test]
async fn a_frame_of_the_limit_passes_and_one_byte_more_closes_the_socket_with_1009() {
    let server = serve(Limits { max_frame_bytes: 4096, ..Limits::default() }).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    client.send_text("x".repeat(4096)).await;
    let answer = client.next().await;
    assert_eq!((answer["t"].as_str(), answer["code"].as_str()), (Some("error"), Some("invalid_message")), "{answer}");
    client.send_text("x".repeat(4097)).await;
    let (code, _) = client.read_close().await.expect("a close frame");
    assert_eq!(code, CLOSE_FRAME_TOO_LARGE);
    until("the connection leaves the hub", || server.hub.connection_count() == 0).await;
}

#[tokio::test]
async fn the_default_limit_is_1_mib() {
    let server = serve(Limits::default()).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    client.send_text("x".repeat(1_048_576)).await;
    assert_eq!(client.next().await["code"], "invalid_message");
    client.send_text("x".repeat(1_048_577)).await;
    assert_eq!(client.read_close().await.map(|(code, _)| code), Some(1009));
}

/// A frame over the limit is refused from its header (its payload is never held in memory), and the
/// client still gets the close frame 1009, not a reset: the server sends the close frame and then reads
/// and drops the rest of the frame until the client closes. Many rounds, as the race showed in about one
/// of six runs before the closing handshake.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_frame_just_over_the_limit_and_one_of_5_mib_both_get_close_1009_every_time() {
    const ROUNDS: usize = 40;
    let server = serve(Limits::default()).await;
    for round in 0..ROUNDS {
        for size in [1_048_577, 5 * 1_048_576] {
            let mut client = Client::connect(server.port, &test_id("alice")).await;
            // The server reads the rest of the frame after its close frame: the client's send ends normally,
            // with no reset, and the close frame comes.
            assert!(client.try_send_text("x".repeat(size)).await, "round {round}, {size} bytes: the send was reset");
            assert_eq!(client.read_close().await.map(|(code, _)| code), Some(CLOSE_FRAME_TOO_LARGE), "round {round}, {size} bytes");
        }
    }
}

#[tokio::test]
async fn a_frame_that_is_too_large_before_hello_closes_the_socket_too() {
    let server = serve(Limits { max_frame_bytes: 4096, ..Limits::default() }).await;
    let mut client = Client::connect_raw(server.port).await;
    client.send_text("x".repeat(4097)).await;
    assert_eq!(client.read_close().await.map(|(code, _)| code), Some(1009));
}

// ---- connections ----

#[tokio::test]
async fn the_connection_of_a_user_over_the_limit_gets_an_error_and_1013_and_another_user_is_not_held_back() {
    let server = serve(Limits { max_connections_per_user: 3, ..Limits::default() }).await;
    let mut alice = Vec::new();
    for _ in 0..3 {
        alice.push(Client::connect(server.port, &test_id("alice")).await);
    }
    let alice_id = UserId::from(test_id("alice"));
    assert_eq!(server.hub.user_connections(&alice_id), 3);
    let mut fourth = Client::connect_raw(server.port).await;
    fourth.send(json!({"t": "hello", "protocol": 9, "token": token("alice")})).await;
    let refusal = fourth.next().await;
    assert_eq!((refusal["t"].as_str(), refusal["code"].as_str()), (Some("error"), Some("too_many_connections")), "{refusal}");
    assert_eq!(fourth.read_close().await.map(|(code, _)| code), Some(CLOSE_TRY_AGAIN));
    // The refused connection is not counted: closing one of the three makes room.
    assert_eq!(server.hub.user_connections(&alice_id), 3);
    let _bob = Client::connect(server.port, &test_id("bob")).await;
    drop(alice.pop());
    until("a slot of alice is free", || server.hub.user_connections(&alice_id) == 2).await;
    let _again = Client::connect(server.port, &test_id("alice")).await;
    drop(alice);
    drop(_again);
    until("every count is back to 0", || server.hub.user_connections(&alice_id) == 0 && server.hub.open_sockets() == 1).await;
    drop(_bob);
    until("every socket is gone", || server.hub.open_sockets() == 0 && server.hub.connection_count() == 0).await;
}

#[tokio::test]
async fn the_total_limit_refuses_the_upgrade_with_503_and_a_closed_socket_frees_its_place() {
    let server = serve(Limits { max_connections: 2, ..Limits::default() }).await;
    let first = Client::try_connect_raw(server.port, None).await.unwrap();
    let second = Client::try_connect_raw(server.port, None).await.unwrap();
    assert_eq!(server.hub.open_sockets(), 2, "a socket counts before its hello");
    assert!(matches!(Client::try_connect_raw(server.port, None).await, Err(503)));
    drop(first);
    until("a place is free", || server.hub.open_sockets() == 1).await;
    let mut third = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(third.next_ping().await, json!({"t": "pong"}));
    drop((second, third));
    until("every place is free", || server.hub.open_sockets() == 0).await;
    // Open, close and open again, many times, within a limit of one place.
    let single = serve(Limits { max_connections: 1, ..Limits::default() }).await;
    for _ in 0..5 {
        let client = Client::connect(single.port, &test_id("alice")).await;
        drop(client);
        until("the place is free", || single.hub.open_sockets() == 0).await;
    }
}

/// A client that has read its close frame (here after a refusal, and after a frame over the limit) and
/// connects again at once finds its places free, also at the edge of both limits. The test holds every
/// connection task just after its close frame and at its very end, so a place that is given back after the
/// close frame never comes in time: the order is forced, not left to the scheduler.
#[tokio::test]
async fn a_client_that_read_its_close_frame_connects_again_at_once_at_the_edge_of_the_limits() {
    let limits = Limits { max_connections: 2, max_connections_per_user: 1, max_frame_bytes: 4096, ..Limits::default() };
    let server = serve(limits).await;
    let _closes = server.hub.hold_closes().await;
    let _ends = server.hub.hold_task_ends().await;
    let mut alice = Client::connect(server.port, &test_id("alice")).await;
    // The refused socket is the second of two places.
    let mut refused = Client::connect_raw(server.port).await;
    refused.send(json!({"t": "hello", "protocol": 9, "token": token("alice")})).await;
    assert_eq!(refused.next().await["code"], "too_many_connections");
    assert_eq!(refused.read_close().await.map(|(code, _)| code), Some(CLOSE_TRY_AGAIN));
    let mut bob = Client::try_connect_raw(server.port, None).await.expect("the refused socket held its place after its close frame");
    bob.send(json!({"t": "hello", "protocol": 9, "token": token("bob")})).await;
    assert_eq!(bob.next().await["t"], "ready");
    // Both limits are full now. The server closes alice's connection; alice connects again at once.
    alice.send_text("x".repeat(4097)).await;
    assert_eq!(alice.read_close().await.map(|(code, _)| code), Some(CLOSE_FRAME_TOO_LARGE));
    let mut again = Client::try_connect_raw(server.port, None).await.expect("the closed socket held its place after its close frame");
    again.send(json!({"t": "hello", "protocol": 9, "token": token("alice")})).await;
    assert_eq!(again.next().await["t"], "ready", "the closed connection held alice's place after its close frame");
}

/// Every way that a connection ends gives each of its places back exactly once, and drops its session (its
/// registration in the hub). When the server closes, the counts are down when the client has read the close
/// frame, with the task held just after the send; when the client closes, the test waits for the counts (an
/// event of the hub, under the hang guard). The tasks are held at their end meanwhile, and the counts stay
/// at 0 after they end. Many rounds, so that a leak or a second give-back adds up.
#[tokio::test]
async fn every_way_out_of_a_connection_gives_its_places_back_exactly_once() {
    const ROUNDS: usize = 10;
    let alice_id = UserId::from(test_id("alice"));
    let limits = Limits {
        max_connections: 4,
        max_connections_per_user: 1,
        max_frame_bytes: 4096,
        commit_buffer: 2,
        sub_queries: 1,
        ..Limits::default()
    };
    let server = serve(limits).await;
    let hub = &server.hub;
    // The sockets, alice's connections, and the connections registered in the hub (their sessions).
    let counts = || (hub.open_sockets(), hub.user_connections(&alice_id), hub.connection_count());
    let closes = hub.hold_closes().await;
    let ends = hub.hold_task_ends().await;
    let hello = |token: &str, protocol: u32| json!({"t": "hello", "protocol": protocol, "token": token});
    let all_gone =
        |hub: &ferrobase_sync::server::Hub| hub.open_sockets() == 0 && hub.user_connections(&alice_id) == 0 && hub.connection_count() == 0;
    for round in 0..ROUNDS {
        // A refused hello (the user's limit), then a frame over the limit after hello.
        let mut holder = Client::connect(server.port, &test_id("alice")).await;
        let mut refused = Client::connect_raw(server.port).await;
        refused.send(hello(&token("alice"), 9)).await;
        assert_eq!(refused.next().await["code"], "too_many_connections");
        assert_eq!(refused.read_close().await.map(|(code, _)| code), Some(CLOSE_TRY_AGAIN));
        assert_eq!(counts(), (1, 1, 1), "round {round}: a refused hello");
        holder.send_text("x".repeat(4097)).await;
        assert_eq!(holder.read_close().await.map(|(code, _)| code), Some(CLOSE_FRAME_TOO_LARGE));
        assert_eq!(counts(), (0, 0, 0), "round {round}: a frame over the limit after hello");
        // A frame over the limit before hello.
        let mut raw = Client::connect_raw(server.port).await;
        raw.send_text("x".repeat(4097)).await;
        assert_eq!(raw.read_close().await.map(|(code, _)| code), Some(CLOSE_FRAME_TOO_LARGE));
        assert_eq!(counts(), (0, 0, 0), "round {round}: a frame over the limit before hello");
        // The refusals of a hello: a protocol that the server does not speak, the token of an unknown user, a token that
        // the authenticator cannot read.
        for (hello, code, close) in [
            (hello(&token("alice"), 999), "unsupported_protocol", CLOSE_UNSUPPORTED_PROTOCOL),
            (hello(&token("nobody"), 9), "invalid_token", CLOSE_AUTH),
            (hello("not-a-token", 9), "invalid_token", CLOSE_AUTH),
        ] {
            let mut raw = Client::connect_raw(server.port).await;
            raw.send(hello).await;
            assert_eq!(raw.next().await["code"], code);
            assert_eq!(raw.read_close().await.map(|(code, _)| code), Some(close));
            assert_eq!(counts(), (0, 0, 0), "round {round}: {code}");
        }
        // The client closes, with a close frame or by dropping the TCP connection, before and after hello.
        let mut closing = Client::connect(server.port, &test_id("alice")).await;
        closing.send_close().await;
        hub.until(&format!("round {round}: a close frame after hello frees all"), all_gone).await;
        let mut closing = Client::connect_raw(server.port).await;
        closing.send_close().await;
        hub.until(&format!("round {round}: a close frame before hello frees all"), all_gone).await;
        drop(Client::connect(server.port, &test_id("alice")).await);
        hub.until(&format!("round {round}: a dropped socket after hello frees all"), all_gone).await;
        drop(Client::connect_raw(server.port).await);
        hub.until(&format!("round {round}: a dropped socket before hello frees all"), all_gone).await;
    }
    // A client that falls behind: the hub drops it, and the task sends close 1013.
    let mut slow = Client::connect(server.port, &test_id("alice")).await;
    let held = hub.hold_sub_permits().await;
    slow.send(json!({"t": "sub", "id": "s1", "collection": "notes/notes", "where": null})).await;
    // The pong comes after the server read the `sub`, which waits for its permit now and makes the task busy.
    assert_eq!(slow.next_ping().await, json!({"t": "pong"}));
    let alice = ferrobase_data::test_user(test_id("alice"), "member");
    for index in 0..3 {
        let row = json!({"id": test_id(&format!("n{index}")), "title": "t"});
        server.write_as(&alice, json!([{"op": "insert", "collection": "notes/notes", "row": row}])).unwrap();
    }
    drop(held);
    assert_eq!(slow.read_close().await, Some((CLOSE_TRY_AGAIN, "fell_behind".to_string())));
    assert_eq!(counts(), (0, 0, 0), "a client that fell behind");
    assert!(hub.live_tasks() > 0, "the tasks are still held");
    drop((closes, ends));
    hub.until("every task ends", |hub| hub.live_tasks() == 0).await;
    assert_eq!(counts(), (0, 0, 0), "the end of the tasks gave nothing back a second time");
    assert_eq!(hub.closing_sockets(), 0);
}

/// When the server closes a connection, it frees all that the connection holds before the close frame:
/// its session and registration, and its `sub` that waits for a permit. So after the close frame the
/// socket holds nothing that the limits bound, also while it still sends or drains: here the task is held
/// just after its close frame, and the freed permit serves another connection meanwhile.
#[tokio::test]
async fn a_closed_connection_holds_nothing_but_its_socket_after_its_close_frame() {
    let server = serve(Limits { max_frame_bytes: 4096, sub_queries: 1, ..Limits::default() }).await;
    let hub = &server.hub;
    let (_closes, _ends) = (hub.hold_closes().await, hub.hold_task_ends().await);
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let held = hub.hold_sub_permits().await;
    client.send(json!({"t": "sub", "id": "s1", "collection": "notes/notes", "where": null})).await;
    // The pong comes after the server read the `sub`, which waits for its permit now.
    assert_eq!(client.next_ping().await, json!({"t": "pong"}));
    assert_eq!((hub.connection_count(), hub.sub_queries().waiting), (1, 1));
    client.send_text("x".repeat(4097)).await;
    assert_eq!(client.read_close().await.map(|(code, _)| code), Some(CLOSE_FRAME_TOO_LARGE));
    let queries = hub.sub_queries();
    assert_eq!((hub.connection_count(), queries.waiting, queries.queued_commits), (0, 0, 0), "the closed connection holds its state");
    // The one permit of the `sub` queries is free: the closed connection's `sub` no longer waits for it.
    drop(held);
    let mut other = Client::connect(server.port, &test_id("bob")).await;
    other.send(json!({"t": "sub", "id": "s1", "collection": "notes/notes", "where": null})).await;
    assert_eq!(other.next().await["t"], "snapshot");
}

/// The closing budget bounds the sockets that the server still holds after they stopped counting in the
/// connection limits. With the budget full (one socket, held just after its close frame), each next socket
/// that the server closes is dropped at once: its task ends, with no close handshake and no drain, and the
/// server never holds more than the connection limit plus the budget.
#[tokio::test]
async fn a_close_past_the_closing_budget_drops_the_socket_at_once() {
    let limits = Limits { max_connections: 4, max_closing_sockets: 1, max_frame_bytes: 4096, ..Limits::default() };
    let server = serve(limits).await;
    let hub = &server.hub;
    let closes = hub.hold_closes().await;
    let mut first = Client::connect_raw(server.port).await;
    first.send_text("x".repeat(4097)).await;
    assert_eq!(first.read_close().await.map(|(code, _)| code), Some(CLOSE_FRAME_TOO_LARGE));
    assert_eq!((hub.open_sockets(), hub.closing_sockets(), hub.live_tasks()), (0, 1, 1));
    for round in 0..5 {
        let mut next = Client::connect_raw(server.port).await;
        // The server may drop the socket during the send, and the close frame of its one try may come or not.
        let _ = next.try_send_text("x".repeat(4097)).await;
        let _ = next.read_close().await;
        hub.until(&format!("round {round}: the socket past the budget is dropped at once"), |hub| hub.live_tasks() == 1).await;
        assert_eq!((hub.open_sockets(), hub.closing_sockets()), (0, 1), "round {round}");
    }
    drop(closes);
    drop(first);
    hub.until("the first socket ends its drain", |hub| hub.live_tasks() == 0).await;
    assert_eq!(hub.closing_sockets(), 0);
}

/// A frame of the client that comes after the server's close frame does not lose that close frame (the close handshake
/// of RFC 6455, section 7.1.1). A socket that is dropped with an unread byte ends with a reset (RST), and a reset can
/// erase the close frame before the client reads it. So the server reads after its close frame until the client's
/// close frame or the end of the socket, and drops the socket only then. Held step: the task waits just after its close
/// frame while the client sends a `ping`, so the `ping` always comes after the close frame.
#[tokio::test]
async fn a_ping_after_the_close_frame_does_not_lose_the_close_frame() {
    let server = serve(Limits::default()).await;
    let hub = &server.hub;
    let alice = test_id("alice");
    let mut client = Client::connect(server.port, &alice).await;
    let closes = hub.hold_closes().await;
    Sockets::end_user(hub.as_ref(), &UserId::from(alice.clone()));
    hub.until("the task sent its close frame", |hub| hub.held_closes() == 1).await;
    client.send(json!({"t": "ping"})).await;
    drop(closes);
    // The task reads the ping after its close frame, or (with no handshake) drops the socket with the ping unread.
    hub.until("the task read the ping or ended", |hub| hub.frames_read_after_close() >= 1 || hub.live_tasks() == 0).await;
    assert_eq!(hub.live_tasks(), 1, "the server dropped the socket before the client's close frame");
    assert_eq!(client.read_close().await.map(|(code, _)| code), Some(CLOSE_SESSION_ENDED), "the close frame is lost");
    // The client's answer to the close frame ends the handshake, and the server drops the socket.
    hub.until("the task ends after the client's close frame", |hub| hub.live_tasks() == 0).await;
    assert_eq!(hub.closing_sockets(), 0);
}

/// The closes of the server's times give the places back before the close frame too: the idle time after
/// hello and the time to send hello.
#[tokio::test]
async fn the_closes_of_the_idle_times_give_the_places_back_before_the_close_frame() {
    let alice_id = UserId::from(test_id("alice"));
    let limits = Limits { idle_timeout: Duration::from_millis(200), pre_hello_timeout: Duration::from_millis(200), ..Limits::default() };
    let server = serve(limits).await;
    let hub = &server.hub;
    let closes = hub.hold_closes().await;
    let ends = hub.hold_task_ends().await;
    let mut idle = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(idle.read_close().await, Some((CLOSE_IDLE, "idle".to_string())));
    assert_eq!((hub.open_sockets(), hub.user_connections(&alice_id), hub.connection_count()), (0, 0, 0), "an idle connection");
    let mut silent = Client::connect_raw(server.port).await;
    assert_eq!(silent.read_close().await, Some((CLOSE_IDLE, "no_hello".to_string())));
    assert_eq!(hub.open_sockets(), 0, "a socket with no hello");
    drop((closes, ends));
    hub.until("every task ends", |hub| hub.live_tasks() == 0).await;
    assert_eq!((hub.open_sockets(), hub.user_connections(&alice_id)), (0, 0));
}

// ---- the rate of messages ----

#[tokio::test]
async fn the_message_over_the_rate_is_refused_with_its_id_and_the_connection_stays() {
    // `hello` is a message: it takes one of the 10 tokens of the burst. The bucket never refills, so the
    // result does not depend on the speed of the machine.
    let server = serve(Limits { rate_per_second: 0, rate_burst: 10, ..Limits::default() }).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    for index in 0..12 {
        client.send(bad_sub(&format!("s{index}"))).await;
    }
    for index in 0..12 {
        let answer = client.next().await;
        let expected = if index < 9 { "unknown_collection" } else { "rate_limited" };
        assert_eq!((answer["code"].as_str(), answer["id"].as_str()), (Some(expected), Some(format!("s{index}").as_str())), "{answer}");
    }
    // A write gets a writeResult.
    let written =
        client.write("w1", json!([{"op": "insert", "collection": "notes/notes", "row": {"id": test_id("n1"), "title": "t"}}])).await;
    assert_eq!(
        (written["ok"].clone(), written["error"]["code"].clone(), written["id"].clone()),
        (json!(false), json!("rate_limited"), json!("w1")),
        "{written}"
    );
    // A frame that does not parse is a message too.
    client.send_text("not json".into()).await;
    assert_eq!(client.next().await["code"], "rate_limited");
    // `unsub` and `ping` are never refused: no error comes, and each ping gets its pong.
    for index in 0..30 {
        client.send(json!({"t": "unsub", "id": format!("s{index}")})).await;
        client.send(json!({"t": "ping"})).await;
        assert_eq!(client.next().await, json!({"t": "pong"}), "frame {index}");
    }
}

#[tokio::test]
async fn the_bucket_refills() {
    // One token a second. `hello` takes one of the 2 tokens of the burst.
    let server = serve(Limits { rate_per_second: 1, rate_burst: 2, ..Limits::default() }).await;
    // The server's bucket starts when the socket opens, so the time runs from before the connect.
    let started = Instant::now();
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    client.send(bad_sub("a0")).await;
    client.send(bad_sub("a1")).await;
    let first = client.next().await;
    let second = client.next().await;
    assert_eq!(first["code"], "unknown_collection");
    // The second sub is refused unless a whole second passed (a very slow machine): then it took the new token.
    if started.elapsed() < Duration::from_millis(900) {
        assert_eq!(second["code"], "rate_limited", "{second}");
    }
    // After a wait well above one second, the bucket has at least one token again: the next message passes.
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    client.send(bad_sub("b0")).await;
    assert_eq!(client.next().await["code"], "unknown_collection");
}

// ---- idle sockets ----

#[tokio::test]
async fn a_client_that_sends_nothing_is_closed_with_4000() {
    let server = serve(Limits { idle_timeout: Duration::from_millis(200), ..Limits::default() }).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    assert_eq!(client.read_close().await.map(|(code, _)| code), Some(CLOSE_IDLE));
    until("the connection leaves the hub", || server.hub.connection_count() == 0 && server.hub.open_sockets() == 0).await;
}

#[tokio::test]
async fn a_client_that_sends_pings_or_answers_pings_stays() {
    // The idle time is ten ping intervals: a slow machine that delays a ping by a few intervals keeps the socket.
    let limits = Limits { idle_timeout: Duration::from_millis(2_000), ping_interval: Duration::from_millis(200), ..Limits::default() };
    let server = serve(limits).await;
    // Application pings, more often than the idle time, for longer than the idle time.
    let mut sender = Client::connect(server.port, &test_id("alice")).await;
    for _ in 0..12 {
        sender.send(json!({"t": "ping"})).await;
        assert_eq!(sender.next().await, json!({"t": "pong"}));
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    // A client that only reads answers the WebSocket pings of the server: the client library sends the pong.
    let mut reader = Client::connect(server.port, &test_id("bob")).await;
    reader.listen(Duration::from_millis(3_000)).await;
    reader.send(json!({"t": "ping"})).await;
    assert_eq!(reader.next().await, json!({"t": "pong"}), "the connection that answered pings is open");
}

#[tokio::test]
async fn the_idle_time_runs_during_a_permit_wait_and_a_client_that_pings_stays() {
    // A `sub` waits for a permit for longer than the idle time. The task still reads the socket: a client
    // that sends pings gets each pong at once and stays; a client that sends nothing is closed with 4000.
    let limits = Limits { idle_timeout: Duration::from_millis(300), sub_queries: 1, ..Limits::default() };
    let server = serve(limits).await;
    let held = server.hub.hold_sub_permits().await;
    let mut pinging = Client::connect(server.port, &test_id("alice")).await;
    pinging.send(json!({"t": "sub", "id": "s", "collection": "notes/notes", "where": null})).await;
    let mut silent = Client::connect(server.port, &test_id("bob")).await;
    silent.send(json!({"t": "sub", "id": "s", "collection": "notes/notes", "where": null})).await;
    until("both subs wait", || server.hub.sub_queries().waiting == 2).await;
    for round in 0..8 {
        pinging.send(json!({"t": "ping"})).await;
        assert_eq!(pinging.next().await, json!({"t": "pong"}), "round {round}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(silent.read_close().await.map(|(code, _)| code), Some(CLOSE_IDLE));
    drop(held);
    assert_eq!(pinging.next().await["t"], "snapshot");
}

#[tokio::test]
async fn a_socket_with_no_valid_hello_is_closed_after_the_pre_hello_time_also_when_it_sends_frames() {
    assert_eq!(PRE_HELLO_TIMEOUT, Duration::from_secs(10));
    // The idle time is long: the close comes from the pre-hello time.
    let limits = Limits { pre_hello_timeout: Duration::from_millis(300), idle_timeout: Duration::from_secs(60), ..Limits::default() };
    let server = serve(limits).await;
    // Never sends anything.
    let mut silent = Client::connect_raw(server.port).await;
    assert_eq!(silent.read_close().await, Some((CLOSE_IDLE, "no_hello".to_string())));
    // Frames that are no hello do not move the time. The bucket is empty soon, so most get rate_limited.
    let mut noisy = Client::connect_raw(server.port).await;
    let mut closed = None;
    for _ in 0..400 {
        noisy.send_text("noise".into()).await;
        if let Ok(close) = tokio::time::timeout(Duration::from_millis(25), noisy.read_close()).await {
            closed = Some(close);
            break;
        }
    }
    assert_eq!(closed.flatten().map(|(code, _)| code), Some(CLOSE_IDLE), "the noise kept the socket open");
    // A connection with a session is not bound by the pre-hello time.
    let mut ready = Client::connect(server.port, &test_id("alice")).await;
    ready.listen(Duration::from_millis(600)).await;
    assert_eq!(ready.next_ping().await, json!({"t": "pong"}));
}

#[tokio::test]
async fn an_invalid_token_gets_the_error_and_then_close_4002_at_once() {
    // The pre-hello time and the idle time are long: the close comes from the refusal.
    let server = serve(Limits::default()).await;
    let mut refused = Client::connect_raw(server.port).await;
    refused.send(json!({"t": "hello", "protocol": 9, "token": token("nobody")})).await;
    assert_eq!(refused.next().await["code"], "invalid_token");
    assert_eq!(refused.read_close().await, Some((CLOSE_AUTH, "invalid_token".to_string())));
    until("the socket is gone", || server.hub.open_sockets() == 0).await;
}

#[tokio::test]
async fn before_hello_every_message_takes_a_token_also_ping_and_unsub() {
    let server = serve(Limits { rate_per_second: 0, rate_burst: 4, ..Limits::default() }).await;
    let mut client = Client::connect_raw(server.port).await;
    client.send(json!({"t": "ping"})).await;
    client.send(json!({"t": "unsub", "id": "s1"})).await;
    client.send(json!({"t": "ping"})).await;
    client.send(json!({"t": "unsub", "id": "s2"})).await;
    for _ in 0..4 {
        assert_eq!(client.next().await["code"], "not_ready");
    }
    client.send(json!({"t": "ping"})).await;
    client.send(json!({"t": "unsub", "id": "s3"})).await;
    client.send(json!({"t": "hello", "protocol": 9, "token": token("alice")})).await;
    for _ in 0..3 {
        assert_eq!(client.next().await["code"], "rate_limited");
    }
}

#[tokio::test]
async fn an_id_longer_than_128_bytes_is_invalid_message_and_is_not_echoed() {
    assert_eq!(MAX_ID_BYTES, 128);
    let server = serve(Limits::default()).await;
    let (long, fits) = ("x".repeat(MAX_ID_BYTES + 1), "y".repeat(MAX_ID_BYTES));
    // Before hello.
    let mut raw = Client::connect_raw(server.port).await;
    raw.send(json!({"t": "unsub", "id": long})).await;
    let answer = raw.next().await;
    assert_eq!((answer["code"].as_str(), answer.get("id")), (Some("invalid_message"), None), "{answer}");
    raw.send(json!({"t": "sub", "id": fits, "collection": "notes/notes", "where": null})).await;
    assert_eq!(raw.next().await, json!({"t": "error", "code": "not_ready", "message": "send hello first", "id": fits}));
    // After hello: sub, unsub, write, and a frame that does not parse.
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let frames = [
        json!({"t": "sub", "id": long, "collection": "notes/notes", "where": null}),
        json!({"t": "unsub", "id": long}),
        json!({"t": "write", "id": long, "key": "0123456789abcdef", "ops": []}),
        json!({"t": "sub", "id": long, "collection": "notes/notes", "where": null, "nope": 1}),
    ];
    for frame in frames {
        client.send(frame.clone()).await;
        let answer = client.next().await;
        assert_eq!(
            (answer["t"].as_str(), answer["code"].as_str(), answer.get("id")),
            (Some("error"), Some("invalid_message"), None),
            "{frame}: {answer}"
        );
        assert!(!answer.to_string().contains(&long), "{answer}");
    }
    // An id of 128 bytes is echoed.
    client.send(json!({"t": "sub", "id": fits, "collection": "notes/nothing", "where": null})).await;
    assert_eq!(client.next().await["id"], json!(fits));
}

#[tokio::test]
async fn a_rate_limited_frame_with_a_long_id_is_not_echoed() {
    let server = serve(Limits { rate_per_second: 0, rate_burst: 1, ..Limits::default() }).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let long = "x".repeat(MAX_ID_BYTES + 1);
    client.send(json!({"t": "write", "id": long, "key": "0123456789abcdef", "ops": []})).await;
    let answer = client.next().await;
    assert_eq!((answer["t"].as_str(), answer["code"].as_str(), answer.get("id")), (Some("error"), Some("rate_limited"), None), "{answer}");
}

// ---- a slow client ----

#[tokio::test]
async fn a_client_that_falls_behind_is_closed_with_1013_and_its_queue_is_bounded() {
    const BUFFER: usize = 2;
    let server = start_with_config(SCHEMA, config(Limits { commit_buffer: BUFFER, sub_queries: 1, ..Limits::default() })).await;
    let mut slow = Client::connect(server.port, &test_id("alice")).await;
    // The task of this connection waits for a permit of the queries of `sub`, so it takes no commit.
    let held = server.hub.hold_sub_permits().await;
    slow.send(json!({"t": "sub", "id": "s1", "collection": "notes/notes", "where": null})).await;
    until("the sub waits", || server.hub.sub_queries().waiting == 1).await;
    let alice = ferrobase_data::test_user(test_id("alice"), "member");
    for index in 0..=BUFFER {
        server
            .write_as(
                &alice,
                json!([{"op": "insert", "collection": "notes/notes", "row": {"id": test_id(&format!("n{index}")), "title": "t"}}]),
            )
            .unwrap();
    }
    // The hub dropped the connection at once: the channel held `BUFFER` commits, no more.
    assert_eq!(server.hub.connection_count(), 0);
    drop(held);
    let (code, reason) = slow.read_close().await.expect("a close frame");
    assert_eq!((code, reason.as_str()), (CLOSE_TRY_AGAIN, "fell_behind"));
    until("the socket is gone", || server.hub.open_sockets() == 0).await;
}

/// While a `sub` waits and the queue of client frames is full, the server does not read the socket: the
/// idle time does not run against the client then (the server chose not to read), so a live client is not
/// closed with 4000.
#[tokio::test]
async fn a_full_frame_queue_during_a_permit_wait_does_not_count_as_idle() {
    // A burst of 3: the frame queue holds 3 frames.
    let limits = Limits { idle_timeout: Duration::from_millis(300), sub_queries: 1, rate_burst: 3, ..Limits::default() };
    let server = serve(limits).await;
    let held = server.hub.hold_sub_permits().await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    client.send(json!({"t": "sub", "id": "s", "collection": "notes/notes", "where": null})).await;
    until("the sub waits", || server.hub.sub_queries().waiting == 1).await;
    for index in 0..4 {
        client.send(json!({"t": "unsub", "id": format!("x{index}")})).await;
    }
    // Longer than the idle time; the queue is full, so the server reads nothing meanwhile.
    client.expect_none(Duration::from_millis(700)).await;
    drop(held);
    assert_eq!(client.next().await["t"], "snapshot");
    assert_eq!(client.next_ping().await, json!({"t": "pong"}));
}

/// Sends a raw HTTP upgrade request with these extra header lines and returns the response head.
async fn upgrade_response(port: u16, headers: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let request = format!("GET /ws HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n{headers}\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut buffer = vec![0_u8; 4096];
    let read = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buffer)).await.unwrap().unwrap();
    String::from_utf8_lossy(&buffer[..read]).to_string()
}

#[tokio::test]
async fn the_handshake_refuses_a_bad_key_with_400_and_a_wrong_version_with_426_and_the_version_header() {
    let server = serve(Limits::default()).await;
    let good = "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n";
    assert!(upgrade_response(server.port, &format!("{good}Sec-WebSocket-Version: 13\r\n")).await.starts_with("HTTP/1.1 101"));
    for key in [
        "",
        "Sec-WebSocket-Key: short\r\n",
        "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ\r\n",
        "Sec-WebSocket-Key: !!!!!!!!!!!!!!!!!!!!!!==\r\n",
    ] {
        let head = upgrade_response(server.port, &format!("{key}Sec-WebSocket-Version: 13\r\n")).await;
        assert!(head.starts_with("HTTP/1.1 400"), "{key:?}: {head}");
    }
    for version in ["", "Sec-WebSocket-Version: 8\r\n"] {
        let head = upgrade_response(server.port, &format!("{good}{version}")).await;
        assert!(head.starts_with("HTTP/1.1 426"), "{version:?}: {head}");
        assert!(head.to_ascii_lowercase().contains("sec-websocket-version: 13"), "{head}");
    }
}

// ---- the `call` frame (protocol 8): the refusals before dispatch, each with a twin that passes ----

fn call(id: &str) -> Value {
    json!({"t": "call", "id": id, "name": "notes.nothing", "args": null})
}

/// The `unknown_function` answer that a valid call gets until a function table exists.
fn assert_unknown_function(answer: &Value, id: &str) {
    assert_eq!(
        (answer["t"].as_str(), answer["id"].as_str(), answer["ok"].as_bool(), answer["error"]["code"].as_str()),
        (Some("callResult"), Some(id), Some(false), Some("unknown_function")),
        "{answer}"
    );
}

#[tokio::test]
async fn a_call_after_hello_gets_an_unknown_function_call_result_with_its_id() {
    let server = serve(Limits::default()).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    client.send(call("c1")).await;
    assert_unknown_function(&client.next().await, "c1");
}

#[tokio::test]
async fn a_call_before_hello_gets_not_ready_with_its_id() {
    let server = serve(Limits::default()).await;
    let mut raw = Client::connect_raw(server.port).await;
    raw.send(call("c1")).await;
    assert_eq!(raw.next().await, json!({"t": "error", "code": "not_ready", "message": "send hello first", "id": "c1"}));
    // The twin: after hello the same frame is dispatched.
    raw.send(json!({"t": "hello", "protocol": 9, "token": token("alice")})).await;
    assert_eq!(raw.next().await["t"], "ready");
    raw.send(call("c1")).await;
    assert_unknown_function(&raw.next().await, "c1");
}

#[tokio::test]
async fn a_call_id_over_128_bytes_is_invalid_message_and_is_not_echoed() {
    let server = serve(Limits::default()).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    client.send(call(&"x".repeat(MAX_ID_BYTES + 1))).await;
    let answer = client.next().await;
    assert_eq!(
        (answer["t"].as_str(), answer["code"].as_str(), answer.get("id")),
        (Some("error"), Some("invalid_message"), None),
        "{answer}"
    );
    // The twin: an id of exactly 128 bytes passes.
    let fits = "y".repeat(MAX_ID_BYTES);
    client.send(call(&fits)).await;
    assert_unknown_function(&client.next().await, &fits);
}

#[tokio::test]
async fn a_call_id_with_a_control_character_is_invalid_message_and_is_not_echoed() {
    let server = serve(Limits::default()).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    for bad in ["c\n1", "c\u{1b}[31m", "c\u{2028}1", "c\u{2029}1"] {
        client.send(call(bad)).await;
        let answer = client.next().await;
        assert_eq!((answer["code"].as_str(), answer.get("id")), (Some("invalid_message"), None), "{bad:?}: {answer}");
    }
    client.send(call("c1")).await;
    assert_unknown_function(&client.next().await, "c1");
}

#[tokio::test]
async fn a_rate_limited_call_and_a_call_that_does_not_parse_get_an_error_with_the_call_id() {
    // `hello` takes one token of 4. The bucket never refills.
    let server = serve(Limits { rate_per_second: 0, rate_burst: 4, ..Limits::default() }).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    // A call with no `args` does not parse: an `error` with its id, not a `callResult`.
    client.send(json!({"t": "call", "id": "c0", "name": "notes.nothing"})).await;
    let unparsed = client.next().await;
    assert_eq!(
        (unparsed["t"].as_str(), unparsed["code"].as_str(), unparsed["id"].as_str()),
        (Some("error"), Some("invalid_message"), Some("c0")),
        "{unparsed}"
    );
    // The twin: valid calls pass while the bucket has tokens.
    client.send(call("c1")).await;
    assert_unknown_function(&client.next().await, "c1");
    client.send(call("c2")).await;
    assert_unknown_function(&client.next().await, "c2");
    client.send(call("c3")).await;
    let limited = client.next().await;
    assert_eq!(
        (limited["t"].as_str(), limited["code"].as_str(), limited["id"].as_str()),
        (Some("error"), Some("rate_limited"), Some("c3")),
        "{limited}"
    );
}

/// The three channel frames of a client, with the id `id`.
fn channel_frames(id: &str) -> [Value; 3] {
    [
        json!({"t": "chsub", "id": id, "channel": "notes.cursors:a"}),
        json!({"t": "chunsub", "id": id}),
        json!({"t": "chpub", "id": id, "data": {"x": 1}}),
    ]
}

#[tokio::test]
async fn a_chsub_gets_unknown_channel_and_a_chpub_gets_not_subscribed_with_their_ids() {
    let server = serve(Limits::default()).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    client.send(json!({"t": "chsub", "id": "h1", "channel": "notes.cursors:a"})).await;
    let refused = client.next().await;
    assert_eq!(
        (refused["t"].as_str(), refused["code"].as_str(), refused["id"].as_str()),
        (Some("error"), Some("unknown_channel"), Some("h1")),
        "{refused}"
    );
    client.send(json!({"t": "chpub", "id": "h1", "data": null})).await;
    let refused = client.next().await;
    assert_eq!(
        (refused["t"].as_str(), refused["code"].as_str(), refused["id"].as_str()),
        (Some("error"), Some("not_subscribed"), Some("h1")),
        "{refused}"
    );
    // A `chunsub` has no answer: the next frame is the `pong` of the probe.
    client.send(json!({"t": "chunsub", "id": "h1"})).await;
    client.send(json!({"t": "ping"})).await;
    assert_eq!(client.next().await["t"], "pong");
}

#[tokio::test]
async fn a_chunsub_is_free_of_the_rate_and_a_chsub_takes_a_token() {
    // `hello` takes one token of 3. The bucket never refills.
    let server = serve(Limits { rate_per_second: 0, rate_burst: 3, ..Limits::default() }).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    for _ in 0..10 {
        client.send(json!({"t": "chunsub", "id": "h1"})).await;
    }
    client.send(json!({"t": "ping"})).await;
    assert_eq!(client.next().await["t"], "pong");
    for id in ["h1", "h2"] {
        client.send(json!({"t": "chsub", "id": id, "channel": "notes.cursors"})).await;
        assert_eq!(client.next().await["code"], "unknown_channel");
    }
    client.send(json!({"t": "chsub", "id": "h3", "channel": "notes.cursors"})).await;
    let limited = client.next().await;
    assert_eq!((limited["code"].as_str(), limited["id"].as_str()), (Some("rate_limited"), Some("h3")), "{limited}");
}

#[tokio::test]
async fn a_channel_frame_with_an_id_that_is_too_long_or_has_a_control_character_is_invalid_message_and_is_not_echoed() {
    let server = serve(Limits::default()).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    let long = "x".repeat(MAX_ID_BYTES + 1);
    for bad in [long.as_str(), "h\n1", "h\u{1b}[31m", "h\u{2028}1", "h\u{2029}1"] {
        for frame in channel_frames(bad) {
            client.send(frame.clone()).await;
            let answer = client.next().await;
            assert_eq!((answer["code"].as_str(), answer.get("id")), (Some("invalid_message"), None), "{frame}: {answer}");
        }
    }
    // The twin: an id of exactly 128 bytes passes and is echoed.
    let fits = "y".repeat(MAX_ID_BYTES);
    client.send(json!({"t": "chsub", "id": fits, "channel": "notes.cursors"})).await;
    let answer = client.next().await;
    assert_eq!((answer["code"].as_str(), answer["id"].as_str()), (Some("unknown_channel"), Some(fits.as_str())), "{answer}");
}

#[tokio::test]
async fn a_channel_frame_before_hello_gets_not_ready_with_its_id() {
    let server = serve(Limits::default()).await;
    let mut raw = Client::connect_raw(server.port).await;
    for frame in channel_frames("h1") {
        raw.send(frame.clone()).await;
        assert_eq!(raw.next().await, json!({"t": "error", "code": "not_ready", "message": "send hello first", "id": "h1"}), "{frame}");
    }
}

#[tokio::test]
async fn a_channel_frame_that_does_not_parse_gets_invalid_message_with_its_id() {
    let server = serve(Limits::default()).await;
    let mut client = Client::connect(server.port, &test_id("alice")).await;
    for frame in [
        json!({"t": "chpub", "id": "h1"}),
        json!({"t": "chpub", "id": "h1", "data": 1, "other": 2}),
        json!({"t": "chsub", "id": "h1"}),
        json!({"t": "chunsub", "id": "h1", "channel": "a.b"}),
    ] {
        client.send(frame.clone()).await;
        let answer = client.next().await;
        assert_eq!((answer["code"].as_str(), answer["id"].as_str()), (Some("invalid_message"), Some("h1")), "{frame}: {answer}");
    }
}
