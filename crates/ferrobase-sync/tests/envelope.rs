//! The protocol version in `hello`, the session in `ready`, and the refusal of an unsupported version.
use ferrobase_data::{Database, Options, PackageName, Schema, User, UserId};
use ferrobase_sync::{
    auth::{SessionKind, UserTag},
    protocol::{
        ClientMessage, ClientPlatform, Limit, MIN_PROTOCOL_VERSION, PROTOCOL_VERSION, ReadyAuth, ReadyUser, ServerMessage, Supported,
        WireLimits,
    },
    server::{CLOSE_UNSUPPORTED_PROTOCOL, session_fingerprint},
    test_support::{
        CORE_SCHEMA, Client, TEST_SCHEMA_VERSION, TestAuthenticator, TestClock, TestServer, start, start_with_clock,
        start_with_schema_version, test_id,
    },
};
use serde_json::{Value, json};
use std::time::Duration;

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

async fn serve() -> TestServer {
    start(SCHEMA).await
}

/// The token of the test user `name` ([`TestAuthenticator::token`]).
fn token(name: &str) -> String {
    TestAuthenticator::token(&test_id(name))
}

fn is_hex32(text: &str) -> bool {
    text.len() == 32 && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

async fn ready_of(server: &TestServer, hello: Value) -> Value {
    let mut client = Client::connect_raw(server.port).await;
    client.send(hello).await;
    client.next().await
}

#[test]
fn the_constants_are_version_9_with_a_minimum_of_9() {
    assert_eq!((PROTOCOL_VERSION, MIN_PROTOCOL_VERSION, CLOSE_UNSUPPORTED_PROTOCOL), (9, 9, 4001));
}

#[test]
fn hello_parses_from_the_json_of_the_spec() {
    let alice = token("alice");
    let text = format!(
        r#"{{"t":"hello","protocol":9,"token":"{alice}","schemaVersion":null,"build":null,"platform":null,"resume":"9f2c41d07a6be3184c55e0a2d7f1b936"}}"#
    );
    let ClientMessage::Hello { protocol, token, share, schema_version, build, platform, resume } = serde_json::from_str(&text).unwrap()
    else {
        panic!("not a hello")
    };
    assert_eq!(protocol, 9);
    assert_eq!((token.as_deref(), share), (Some(alice.as_str()), None));
    assert_eq!((schema_version, build, platform), (None, None, None));
    assert_eq!(resume.as_deref(), Some("9f2c41d07a6be3184c55e0a2d7f1b936"));

    let full = format!(r#"{{"t":"hello","protocol":9,"token":"{alice}","schemaVersion":"s1","build":"b1","platform":"android"}}"#);
    let ClientMessage::Hello { schema_version, build, platform, resume, .. } = serde_json::from_str(&full).unwrap() else {
        panic!("not a hello")
    };
    assert_eq!(
        (schema_version.as_deref(), build.as_deref(), platform, resume),
        (Some("s1"), Some("b1"), Some(ClientPlatform::Android), None)
    );
}

#[test]
fn a_hello_without_protocol_counts_as_version_0() {
    let text = format!(r#"{{"t":"hello","token":"{}"}}"#, token("alice"));
    let ClientMessage::Hello { protocol, .. } = serde_json::from_str(&text).unwrap() else { panic!("not a hello") };
    assert_eq!(protocol, 0);
}

#[test]
fn hello_refuses_an_unknown_key_and_a_protocol_that_is_not_an_unsigned_integer() {
    let alice = token("alice");
    for text in [
        format!(r#"{{"t":"hello","protocol":9,"token":"{alice}","other":"x"}}"#),
        // The removed `bundleId`, and a platform that is none of the three.
        format!(r#"{{"t":"hello","protocol":9,"token":"{alice}","bundleId":"b1"}}"#),
        format!(r#"{{"t":"hello","protocol":9,"token":"{alice}","platform":"tv"}}"#),
        // A key that is there must have its type: null is no token (1c Task 13).
        r#"{"t":"hello","protocol":9,"token":null}"#.to_string(),
        r#"{"t":"hello","protocol":9,"token":5}"#.to_string(),
        r#"{"t":"hello","protocol":9,"share":null}"#.to_string(),
        r#"{"t":"hello","protocol":9,"share":5}"#.to_string(),
        format!(r#"{{"t":"hello","protocol":"1","token":"{alice}"}}"#),
        format!(r#"{{"t":"hello","protocol":-1,"token":"{alice}"}}"#),
        format!(r#"{{"t":"hello","protocol":1.5,"token":"{alice}"}}"#),
    ] {
        assert!(serde_json::from_str::<ClientMessage>(&text).is_err(), "{text}");
    }
}

#[test]
fn ready_and_the_refusal_serialize_to_the_json_of_the_spec() {
    let ready = ServerMessage::Ready {
        protocol: 9,
        seq: 57,
        schema_version: "4be1c0d9a2f37e6b18d5c4a09e7f2b61".into(),
        session: "9f2c41d07a6be3184c55e0a2d7f1b936".into(),
        resumed: true,
        time: 1_765_065_600_000,
        user: Some(ReadyUser { id: UserId::from("01JEXAMPLE0000000000000001"), role: "member".into() }),
        user_tag: Some(UserTag::new("0f0e0d0c0b0a09080706050403020100".into())),
        auth: ReadyAuth { kind: "user", mfa: false, scopes: None, package: None, reason: None },
        limits: WireLimits {
            max_frame_bytes: 1_048_576,
            max_limit: 1000,
            max_snapshot_rows: 10_000,
            max_subscriptions: 100,
            write_key_retention_seconds: 604_800,
            rate_per_second: 50,
            rate_burst: 200,
            key_values: 10_000,
            key_set_bytes: 1_048_576,
            connection_key_values: 100_000,
            call_limit_ms: 10_000,
            max_calls_in_flight: 16,
            max_channels: 64,
            max_channel_bytes: 16_384,
            max_documents: 32,
            max_update_bytes: 262_144,
            chunk_bytes: 262_144,
            chunk_window: 8,
            max_transfer_bytes: 67_108_864,
            yjs_rate_per_second: 100,
            yjs_rate_burst: 400,
        },
    };
    assert_eq!(
        serde_json::to_string(&ready).unwrap(),
        r#"{"t":"ready","protocol":9,"seq":57,"schemaVersion":"4be1c0d9a2f37e6b18d5c4a09e7f2b61","session":"9f2c41d07a6be3184c55e0a2d7f1b936","resumed":true,"time":1765065600000,"user":{"id":"01JEXAMPLE0000000000000001","role":"member"},"userTag":"0f0e0d0c0b0a09080706050403020100","auth":{"kind":"user","mfa":false,"scopes":null,"package":null,"reason":null},"limits":{"maxFrameBytes":1048576,"maxLimit":1000,"maxSnapshotRows":10000,"maxSubscriptions":100,"writeKeyRetentionSeconds":604800,"ratePerSecond":50,"rateBurst":200,"keyValues":10000,"keySetBytes":1048576,"connectionKeyValues":100000,"callLimitMs":10000,"maxCallsInFlight":16,"maxChannels":64,"maxChannelBytes":16384,"maxDocuments":32,"maxUpdateBytes":262144,"chunkBytes":262144,"chunkWindow":8,"maxTransferBytes":67108864,"yjsRatePerSecond":100,"yjsRateBurst":400}}"#
    );
    assert_eq!(serde_json::to_string(&ServerMessage::Pong).unwrap(), r#"{"t":"pong"}"#);
    let refusal = ServerMessage::Error {
        code: "unsupported_protocol".into(),
        message: "this server speaks protocol 9 to 9; the client sent protocol 2".into(),
        id: None,
        n: None,
        supported: Some(Supported { min: 9, max: 9 }),
        limit: None,
    };
    assert_eq!(
        serde_json::to_string(&refusal).unwrap(),
        r#"{"t":"error","code":"unsupported_protocol","message":"this server speaks protocol 9 to 9; the client sent protocol 2","supported":{"min":9,"max":9}}"#
    );
    let plain = ServerMessage::Error {
        code: "not_ready".into(),
        message: "m".into(),
        id: Some("s1".into()),
        n: None,
        supported: None,
        limit: None,
    };
    assert_eq!(serde_json::to_string(&plain).unwrap(), r#"{"t":"error","code":"not_ready","message":"m","id":"s1"}"#);
    let keys = ServerMessage::Error {
        code: "invalid_keys".into(),
        message: "m".into(),
        id: Some("k".into()),
        n: Some(3),
        supported: None,
        limit: None,
    };
    assert_eq!(serde_json::to_string(&keys).unwrap(), r#"{"t":"error","code":"invalid_keys","message":"m","id":"k","n":3}"#);
    // `limit` names the limit that refused the frame: the client can cure only some of them.
    for (limit, text) in [
        (Limit::Answer, "answer"),
        (Limit::Subscription, "subscription"),
        (Limit::Connection, "connection"),
        (Limit::Set, "set"),
        (Limit::Search, "search"),
    ] {
        let limited = ServerMessage::Error {
            code: "too_many_rows".into(),
            message: "m".into(),
            id: Some("k".into()),
            n: Some(1),
            supported: None,
            limit: Some(limit),
        };
        let expected = format!(r#"{{"t":"error","code":"too_many_rows","message":"m","id":"k","n":1,"limit":"{text}"}}"#);
        assert_eq!(serde_json::to_string(&limited).unwrap(), expected);
    }
}

#[tokio::test]
async fn protocol_9_gets_ready_with_every_field() {
    let server = serve().await;
    let ready = ready_of(&server, json!({"t": "hello", "protocol": 9, "token": token("alice")})).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    assert_eq!(ready["protocol"], 9);
    // No commit yet: the number that the raw SQL of the start left.
    assert_eq!(ready["seq"], server.database.seq().unwrap());
    assert_eq!(ready["schemaVersion"], TEST_SCHEMA_VERSION);
    assert!(is_hex32(ready["session"].as_str().unwrap()), "{ready}");
    assert_eq!(ready["resumed"], false);
    assert_eq!(
        ready["limits"],
        json!({
            "maxFrameBytes": 1_048_576, "maxLimit": 1000, "maxSnapshotRows": 10_000, "maxSubscriptions": 100,
            "writeKeyRetentionSeconds": 604_800, "ratePerSecond": 50, "rateBurst": 200,
            "keyValues": 10_000, "keySetBytes": 1_048_576, "connectionKeyValues": 100_000,
            "callLimitMs": 30_000, "maxCallsInFlight": 16, "maxChannels": 64, "maxChannelBytes": 16_384,
            "maxDocuments": 32, "maxUpdateBytes": 262_144, "chunkBytes": 262_144, "chunkWindow": 8,
            "maxTransferBytes": 67_108_864, "yjsRatePerSecond": 100, "yjsRateBurst": 400
        }),
    );
    let mut keys: Vec<&str> = ready.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["auth", "limits", "protocol", "resumed", "schemaVersion", "seq", "session", "t", "time", "user", "userTag"]);
    // The test authenticator holds no tag.
    assert_eq!(ready["userTag"], Value::Null);
    assert_eq!(ready["user"], json!({"id": test_id("alice"), "role": "member"}));
    assert_eq!(ready["auth"], json!({"kind": "user", "mfa": false, "scopes": null, "package": null, "reason": null}));
}

#[tokio::test]
async fn ready_carries_the_time_of_the_writers_clock() {
    let clock = TestClock::at(1_765_065_600_000);
    let server = start_with_clock(SCHEMA, clock.clone(), ferrobase_data::DEFAULT_TOMBSTONE_RETENTION).await;
    let hello = json!({"t": "hello", "protocol": 9, "token": token("alice")});
    let first = ready_of(&server, hello.clone()).await;
    assert_eq!((first["t"].as_str(), first["time"].as_i64()), (Some("ready"), Some(1_765_065_600_000)), "{first}");
    clock.advance(Duration::from_secs(90));
    let second = ready_of(&server, hello).await;
    assert_eq!((second["t"].as_str(), second["time"].as_i64()), (Some("ready"), Some(1_765_065_690_000)), "{second}");
}

#[tokio::test]
async fn protocol_5_gets_unsupported_protocol() {
    let server = serve().await;
    let mut client = Client::connect_raw(server.port).await;
    client.send(json!({"t": "hello", "protocol": 5, "token": token("alice")})).await;
    let error = client.next().await;
    assert_eq!(error["t"], "error", "{error}");
    assert_eq!(error["code"], "unsupported_protocol", "{error}");
    assert_eq!(error["supported"], json!({"min": 9, "max": 9}), "{error}");
    assert_eq!(client.close_code().await, Some(CLOSE_UNSUPPORTED_PROTOCOL));
}

#[tokio::test]
async fn ready_names_the_version_of_the_hello_for_each_served_version() {
    let server = serve().await;
    for protocol in MIN_PROTOCOL_VERSION..=PROTOCOL_VERSION {
        let ready = ready_of(&server, json!({"t": "hello", "protocol": protocol, "token": token("alice")})).await;
        assert_eq!((ready["t"].as_str(), ready["protocol"].as_u64()), (Some("ready"), Some(u64::from(protocol))), "{ready}");
    }
}

#[tokio::test]
async fn a_hello_with_the_current_schema_version_and_a_build_is_accepted_and_changes_nothing() {
    let server = serve().await;
    let plain = ready_of(&server, json!({"t": "hello", "protocol": 9, "token": token("alice")})).await;
    let with = ready_of(
        &server,
        json!({"t": "hello", "protocol": 9, "token": token("alice"), "schemaVersion": TEST_SCHEMA_VERSION, "build": "b1", "platform": "ios"}),
    )
    .await;
    assert_eq!(with["t"], "ready", "{with}");
    assert_eq!((with["session"].clone(), with["schemaVersion"].clone()), (plain["session"].clone(), plain["schemaVersion"].clone()));
}

/// The twin of the test above: the bundle id is gone from the hello, and so is the hello that still sends it.
#[tokio::test]
async fn a_hello_with_a_stale_schema_version_is_refused_and_one_with_a_bundle_id_does_not_parse() {
    let server = serve().await;
    let stale = ready_of(&server, json!({"t": "hello", "protocol": 9, "token": token("alice"), "schemaVersion": "something else"})).await;
    assert_eq!(stale["code"], "generation_changed", "{stale}");
    let bundle = ready_of(&server, json!({"t": "hello", "protocol": 9, "token": token("alice"), "bundleId": "b1"})).await;
    assert_eq!(bundle["code"], "invalid_message", "{bundle}");
}

#[tokio::test]
async fn a_hello_with_an_unsupported_protocol_gets_the_refusal_then_close_4001_and_nothing_else() {
    let server = serve().await;
    for hello in [
        json!({"t": "hello", "token": token("alice")}),
        json!({"t": "hello", "protocol": 5, "token": token("alice")}),
        json!({"t": "hello", "protocol": 4, "token": token("alice")}),
        json!({"t": "hello", "protocol": 3, "token": token("alice")}),
        json!({"t": "hello", "protocol": 10, "token": token("alice")}),
        json!({"t": "hello", "protocol": 8, "token": token("alice")}),
        json!({"t": "hello", "protocol": 7_u32, "token": token("alice")}),
        json!({"t": "hello", "protocol": 6, "token": token("alice")}),
        json!({"t": "hello", "protocol": 2, "token": token("alice")}),
        json!({"t": "hello", "protocol": 1, "token": token("alice")}),
        json!({"t": "hello", "protocol": 0, "token": token("alice")}),
        // A newer client may send a field that this version does not know: the version decides first.
        json!({"t": "hello", "protocol": 10, "token": token("alice"), "other": "x"}),
        json!({"t": "hello", "protocol": "2", "token": token("alice")}),
        json!({"t": "hello", "protocol": "1", "token": token("alice")}),
        json!({"t": "hello", "protocol": -1, "token": token("alice")}),
        json!({"t": "hello", "protocol": 1.5, "token": token("alice")}),
        json!({"t": "hello", "protocol": 4_294_967_296_u64, "token": token("alice")}),
        json!({"t": "hello", "protocol": null, "token": token("alice")}),
    ] {
        let mut client = Client::connect_raw(server.port).await;
        client.send(hello.clone()).await;
        let error = client.next().await;
        assert_eq!(error["t"], "error", "{hello}: {error}");
        assert_eq!(error["code"], "unsupported_protocol", "{hello}: {error}");
        assert_eq!(error["supported"], json!({"min": 9, "max": 9}), "{error}");
        assert!(error.get("id").is_none(), "{error}");
        assert!(error["message"].as_str().is_some_and(|m| !m.is_empty()));
        assert_eq!(client.close_code().await, Some(CLOSE_UNSUPPORTED_PROTOCOL), "{hello}");
    }
    assert_eq!(server.hub.connection_count(), 0);
}

#[tokio::test]
async fn the_protocol_is_checked_before_the_user() {
    let server = serve().await;
    let mut client = Client::connect_raw(server.port).await;
    client.send(json!({"t": "hello", "protocol": 4, "token": token("nobody")})).await;
    assert_eq!(client.next().await["code"], "unsupported_protocol");
    assert_eq!(client.close_code().await, Some(CLOSE_UNSUPPORTED_PROTOCOL));
}

#[tokio::test]
async fn a_hello_of_a_supported_protocol_with_an_unknown_key_gets_invalid_message() {
    let server = serve().await;
    let mut client = Client::connect_raw(server.port).await;
    client.send(json!({"t": "hello", "protocol": 9, "token": token("alice"), "other": "x"})).await;
    let error = client.next().await;
    assert_eq!((error["t"].as_str(), error["code"].as_str()), (Some("error"), Some("invalid_message")), "{error}");
    client.send(json!({"t": "hello", "protocol": 9, "token": token("alice")})).await;
    assert_eq!(client.next().await["t"], "ready", "the positive control on the same socket");
}

#[tokio::test]
async fn the_session_is_32_hex_characters_and_equal_for_two_connections_of_one_user() {
    let server = serve().await;
    let first = ready_of(&server, json!({"t": "hello", "protocol": 9, "token": token("alice")})).await;
    let second = ready_of(&server, json!({"t": "hello", "protocol": 9, "token": token("alice")})).await;
    let session = first["session"].as_str().unwrap();
    assert!(is_hex32(session), "{first}");
    assert_eq!(first["session"], second["session"]);
    let bob = ready_of(&server, json!({"t": "hello", "protocol": 9, "token": token("bob")})).await;
    assert_ne!(bob["session"], first["session"]);
}

#[tokio::test]
async fn the_session_is_the_fingerprint_of_the_database_id_the_schema_version_and_the_user() {
    let server = start_with_schema_version(SCHEMA, "a-schema-version").await;
    let ready = ready_of(&server, json!({"t": "hello", "protocol": 9, "token": token("alice")})).await;
    assert_eq!(ready["schemaVersion"], "a-schema-version");
    let user = ferrobase_data::test_user(test_id("alice"), "member");
    let expected = session_fingerprint(server.database.database_id().unwrap(), "a-schema-version", &user, SessionKind::User, false);
    assert_eq!(ready["session"], expected.as_str());
}

#[tokio::test]
async fn resume_equal_to_the_session_gives_resumed_true_and_any_other_value_or_none_gives_false() {
    let server = serve().await;
    let first = ready_of(&server, json!({"t": "hello", "protocol": 9, "token": token("alice")})).await;
    let session = first["session"].as_str().unwrap().to_string();
    assert_eq!(first["resumed"], false);
    let resumed = ready_of(&server, json!({"t": "hello", "protocol": 9, "token": token("alice"), "resume": session})).await;
    assert_eq!((resumed["resumed"].clone(), resumed["session"].clone()), (json!(true), first["session"].clone()));
    for other in [json!("0123456789abcdef0123456789abcdef"), json!(""), Value::Null] {
        let ready = ready_of(&server, json!({"t": "hello", "protocol": 9, "token": token("alice"), "resume": other})).await;
        assert_eq!(ready["resumed"], false, "{other}");
    }
    // The session of another user does not resume.
    let bob = ready_of(&server, json!({"t": "hello", "protocol": 9, "token": token("bob")})).await;
    let cross = ready_of(&server, json!({"t": "hello", "protocol": 9, "token": token("alice"), "resume": bob["session"]})).await;
    assert_eq!(cross["resumed"], false);
}

#[tokio::test]
async fn the_session_differs_when_the_role_of_the_user_changes_between_two_connections() {
    let server = serve().await;
    let hello = json!({"t": "hello", "protocol": 9, "token": token("alice")});
    let before = ready_of(&server, hello.clone()).await;
    server.database.with_writer(|conn| conn.execute("UPDATE users SET role = 'admin' WHERE id = ?1", [test_id("alice")]).unwrap()).unwrap();
    let after = ready_of(&server, json!({"t": "hello", "protocol": 9, "token": token("alice"), "resume": before["session"]})).await;
    assert_ne!(after["session"], before["session"]);
    assert_eq!(after["resumed"], false);
}

#[test]
fn the_fingerprint_differs_with_each_input() {
    let alice = ferrobase_data::test_user(test_id("alice"), "member");
    let print = |database: u64, schema: &str, user: &User| session_fingerprint(database, schema, user, SessionKind::User, false);
    let base = print(7, "schema-a", &alice);
    assert!(is_hex32(&base));
    assert_eq!(base, print(7, "schema-a", &alice));
    assert_ne!(base, print(8, "schema-a", &alice));
    assert_ne!(base, print(7, "schema-b", &alice));
    assert_ne!(base, print(7, "schema-a", &User { role: "admin".into(), ..alice.clone() }));
    assert_ne!(base, print(7, "schema-a", &ferrobase_data::test_user(test_id("bob"), "member")));
    assert_ne!(base, session_fingerprint(7, "schema-a", &alice, SessionKind::User, true));
    assert_ne!(base, session_fingerprint(7, "schema-a", &alice, SessionKind::Impersonation, false));
}

/// Each field is length-prefixed, so no split of the same bytes between two fields gives the same input.
#[test]
fn a_zero_byte_in_a_field_cannot_move_bytes_between_the_user_id_and_the_role() {
    let one = ferrobase_data::test_user("a\0b", "c");
    let two = ferrobase_data::test_user("a", "b\0c");
    let print = |schema: &str, user: &User| session_fingerprint(7, schema, user, SessionKind::User, false);
    assert_ne!(print("schema-a", &one), print("schema-a", &two));
    let three = ferrobase_data::test_user("bc", "d");
    let four = ferrobase_data::test_user("c", "d");
    assert_ne!(print("schema-a", &three), print("schema-ab", &four));
}

#[tokio::test]
async fn two_hubs_on_one_database_with_other_schema_versions_give_other_sessions_and_do_not_resume() {
    let server = start_with_schema_version(SCHEMA, "schema-one").await;
    let other = server.serve_again("schema-two").await;
    let hello = json!({"t": "hello", "protocol": 9, "token": token("alice")});
    let one = ready_of(&server, hello.clone()).await;
    let two = ready_of(&other, hello).await;
    assert_eq!((one["schemaVersion"].as_str(), two["schemaVersion"].as_str()), (Some("schema-one"), Some("schema-two")));
    assert_ne!(one["session"], two["session"]);
    let resumed = ready_of(&other, json!({"t": "hello", "protocol": 9, "token": token("alice"), "resume": one["session"]})).await;
    assert_eq!(resumed["resumed"], false, "{resumed}");
    let back = ready_of(&server, json!({"t": "hello", "protocol": 9, "token": token("alice"), "resume": one["session"]})).await;
    assert_eq!(back["resumed"], true, "{back}");
}

#[tokio::test]
async fn the_session_differs_between_two_databases() {
    let one = serve().await;
    let two = serve().await;
    assert_ne!(one.database.database_id().unwrap(), two.database.database_id().unwrap());
    let hello = json!({"t": "hello", "protocol": 9, "token": token("alice")});
    let (a, b) = (ready_of(&one, hello.clone()).await, ready_of(&two, hello).await);
    assert_ne!(a["session"], b["session"]);
    assert_eq!(a["schemaVersion"], b["schemaVersion"]);
}

fn open_database(dir: &std::path::Path) -> Database {
    let schema = Schema::from_compiled(&PackageName::builtin(), CORE_SCHEMA).unwrap();
    Database::open(dir, schema, Options { on_commit: Box::new(|_| {}), ..Options::default() }).unwrap()
}

#[test]
fn the_database_id_is_stable_across_two_opens_of_one_directory_and_differs_between_directories() {
    let (one, two) = (ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    let first = open_database(one.path()).database_id().unwrap();
    assert_eq!(open_database(one.path()).database_id().unwrap(), first);
    assert_ne!(open_database(two.path()).database_id().unwrap(), first);
}

#[tokio::test]
async fn ready_limits_have_the_call_keys() {
    let server = serve().await;
    let ready = ready_of(&server, json!({"t": "hello", "protocol": PROTOCOL_VERSION, "token": token("alice")})).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    // The wall backstop of the call limit: three times the CPU limit of 10 s (ruling 16 of g88).
    assert_eq!(ready["limits"]["callLimitMs"], 30_000, "{ready}");
    assert_eq!(ready["limits"]["maxCallsInFlight"], 16, "{ready}");
}

#[tokio::test]
async fn ready_limits_have_the_channel_keys() {
    let server = serve().await;
    let ready = ready_of(&server, json!({"t": "hello", "protocol": PROTOCOL_VERSION, "token": token("alice")})).await;
    assert_eq!(ready["t"], "ready", "{ready}");
    assert_eq!(ready["limits"]["maxChannels"], 64, "{ready}");
    assert_eq!(ready["limits"]["maxChannelBytes"], 16_384, "{ready}");
}

#[tokio::test]
async fn protocol_eight_is_refused() {
    let server = serve().await;
    let mut client = Client::connect_raw(server.port).await;
    let eight = PROTOCOL_VERSION - 1;
    client.send(json!({"t": "hello", "protocol": eight, "token": token("alice")})).await;
    let error = client.next().await;
    assert_eq!((eight, error["t"].as_str()), (8, Some("error")), "{error}");
    assert_eq!(error["code"], "unsupported_protocol", "{error}");
    assert_eq!(error["supported"]["max"], 9, "{error}");
    assert_eq!(client.close_code().await, Some(CLOSE_UNSUPPORTED_PROTOCOL));
    let (_, ready) = Client::connect_with_protocol(server.port, &test_id("alice"), 9).await;
    assert_eq!(ready["t"], "ready", "{ready}");
}
