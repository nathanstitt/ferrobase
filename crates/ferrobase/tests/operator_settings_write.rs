//! The write routes of the operator API (plan G16 PR 3). `PUT operator/mfa` runs on the change gate: its group before
//! the body, the body, the dry run, the step-up check, then the write. The last test opens an org of a shard.
//!
//! Test rules: no sleep, no poll, no time bound, no fixed port. `HANG_GUARD` is a failure path only.
use std::collections::BTreeSet;
use std::time::Duration;

use ferrobase::{AuthServe, Embedding, Instance, InstanceSpec, Settings};
use ferrobase_auth::test_support::SettingsPatch;
use ferrobase_js::EngineCounts;
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::{Value, json};

use crate::common;
use crate::common::in_process::{backup_in, convert_service, org_layers, prebuilt_of};
use crate::common::operator_scene::{OperatorScene, code, refusal};
use crate::common::shard::example_copy_with_no_js_listener;

/// `owner` holds `mfa`; `member` holds `backups` only.
const PERMISSIONS: &str = r#"{"owner": ["mfa"], "member": ["backups"]}"#;

/// The settings of the scene (`operator_scene::patch`) with the permissions `permissions`.
fn scene_patch(permissions: &str) -> SettingsPatch {
    SettingsPatch::default()
        .set("auth.roles", "owner,member")
        .set("operator.permissions", permissions)
        .set("auth.stepUpMinutes", "10")
        .set("auth.accessTokenSeconds", "3600")
}

async fn put_mfa(scene: &OperatorScene, bearer: &str, grants: &[&str], body: &Value) -> (u16, Value) {
    let headers: Vec<(&str, &str)> = grants.iter().map(|grant| ("x-ferrobase-step-up", *grant)).collect();
    let answer = scene.send("PUT", "operator/mfa", Some(bearer), &headers, Some(body)).await;
    (answer.0, answer.2)
}

async fn require_mfa(scene: &OperatorScene, bearer: &str) -> Value {
    let (status, _, body) = scene.send("GET", "operator/mfa", Some(bearer), &[], None).await;
    assert_eq!(status, 200, "{body}");
    body["requireMfa"].clone()
}

fn events_of(scene: &OperatorScene) -> BTreeSet<String> {
    let of_mfa = |name: &str| name == "operator.mfa.set" || name == "mfa.required_changed";
    scene.auth.events().into_iter().filter(|event| of_mfa(&event.event)).map(|event| event.event).collect()
}

#[tokio::test]
async fn the_mfa_write_needs_its_group_and_step_up() {
    let scene = OperatorScene::start_with(scene_patch(PERMISSIONS)).await;
    let (_, holder) = scene.user("owner").await;
    let (member, other) = scene.user("member").await;
    let on = json!({"requireMfa": true});

    let answer = put_mfa(&scene, &holder.access_token, &[], &json!({"requireMfa": true, "dryRun": true})).await;
    assert_eq!(answer, (200, json!({"requireMfa": true, "dryRun": true})));
    assert_eq!(require_mfa(&scene, &holder.access_token).await, json!(false), "a dry run writes nothing");
    assert_eq!(events_of(&scene), BTreeSet::new(), "a dry run writes no event");

    for body in [json!({"requireMfa": "x"}), json!({"requireMfa": true, "x": 1}), json!({})] {
        let (status, answer) = put_mfa(&scene, &holder.access_token, &[], &body).await;
        assert_eq!((status, code(&answer)), (400, "invalid_request"), "{body}");
        assert_eq!(answer["error"]["message"], "the body is {requireMfa, dryRun?} with no other key", "{body}");
    }

    let (status, answer) = put_mfa(&scene, &other.access_token, &[], &on).await;
    assert_eq!((status, code(&answer)), (403, "forbidden"), "{answer}");
    let refused: Vec<_> = scene.auth.events().into_iter().filter(|event| event.event == "operator.mfa.set").collect();
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert_eq!(refused[0].user.as_deref(), Some(member.id.as_str()));
    assert_eq!((&refused[0].detail["group"], &refused[0].detail["outcome"]), (&json!("mfa"), &json!("forbidden")), "{refused:?}");

    assert_eq!(put_mfa(&scene, &holder.access_token, &[], &on).await, (200, json!({"requireMfa": true, "dryRun": false})));
    assert_eq!(require_mfa(&scene, &holder.access_token).await, json!(true));
    assert_eq!(events_of(&scene), BTreeSet::from(["mfa.required_changed".to_string(), "operator.mfa.set".to_string()]));

    scene.auth.clock().advance(Duration::from_secs(11 * 60));
    let off = json!({"requireMfa": false});
    let (status, answer) = put_mfa(&scene, &holder.access_token, &[], &off).await;
    assert_eq!((status, code(&answer)), (403, "reauth_required"), "a stale proof: {answer}");
    assert_eq!(require_mfa(&scene, &holder.access_token).await, json!(true), "nothing changed");
    let answer = put_mfa(&scene, &holder.access_token, &[], &json!({"requireMfa": false, "dryRun": true})).await;
    assert_eq!(answer, (200, json!({"requireMfa": false, "dryRun": true})), "a dry run needs no step-up");
}

#[tokio::test]
async fn a_token_needs_a_grant_of_mfa_for_the_mfa_write() {
    let scene = OperatorScene::start().await;
    let (root, signed) = scene.superuser().await;
    let token = scene.auth.api_token(&root, &["read", "admin"]).await;
    let on = json!({"requireMfa": true});
    let (status, answer) = put_mfa(&scene, &token, &[], &on).await;
    assert_eq!((status, code(&answer), &answer["error"]["reason"]), (403, "reauth_required", &json!("grant_missing")));
    let body = json!({"group": "mfa", "fn": "set"});
    let grant = scene.send("POST", "operator/grants", Some(&signed.access_token), &[], Some(&body)).await;
    assert_eq!(grant.0, 201, "{}", grant.2);
    let grant = grant.2["grant"].as_str().expect("a grant").to_string();
    assert_eq!(put_mfa(&scene, &token, &[&grant], &on).await, (200, json!({"requireMfa": true, "dryRun": false})));
}

/// The gate answers a superuser's API token on a change of a superuser session with `session_only`, not `forbidden`.
/// The test route asks for a grantable step-up, so only the gate can give this answer.
#[tokio::test]
async fn a_change_of_a_superuser_session_is_session_only_for_a_token() {
    let scene = OperatorScene::start_with(scene_patch(r#"{"member": ["settings:api"]}"#)).await;
    let (root, signed) = scene.superuser().await;
    let token = scene.auth.api_token(&root, &["read", "admin"]).await;
    let path = "operator/_test/session-change";
    let answer = scene.send("POST", path, Some(&token), &[], None).await;
    assert_eq!((refusal(&answer), &answer.2["error"]["reason"]), ((403, "reauth_required"), &json!("session_only")));
    let events = |scene: &OperatorScene| {
        let kind = "operator.settings.api_token_step_up";
        scene.auth.events().into_iter().filter(|event| event.event == kind).collect::<Vec<_>>()
    };
    assert!(events(&scene).is_empty(), "session_only is no forbidden: {:?}", events(&scene));

    let (member, other) = scene.user("member").await;
    let answer = scene.send("POST", path, Some(&other.access_token), &[], None).await;
    assert_eq!(refusal(&answer), (403, "forbidden"), "a holder of settings:api who is no superuser");
    let rows = events(&scene);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].user.as_deref(), Some(member.id.as_str()));
    assert_eq!((&rows[0].detail["group"], &rows[0].detail["outcome"]), (&json!("settings:api"), &json!("forbidden")));

    let answer = scene.send("POST", path, Some(&signed.access_token), &[], None).await;
    assert_eq!((answer.0, &answer.2), (200, &json!({"proof": "session"})));
}

/// `PUT mfa` in an org of a shard whose supervisor env file is `env`: the answers of a dry run and of the write.
async fn shard_put_mfa(env: &str) -> [(u16, Value); 2] {
    let app = example_copy_with_no_js_listener();
    let prebuilt = prebuilt_of(app.path());
    let (data, supervisor) = (ferrobase_testlog::private_tempdir(), ferrobase_testlog::private_tempdir());
    let spec = InstanceSpec {
        app_dir: app.path(),
        data: data.path(),
        prebuilt: Some(prebuilt.path()),
        source_maps: false,
        settings: Settings { backup: backup_in(data.path()), ..Settings::default() },
        auth: AuthServe::product(),
        engine_counts: EngineCounts::new(),
        embedding: Embedding::Supervised {
            org: "acme".to_string(),
            layers: org_layers(supervisor.path(), env),
            log_routes: ferrobase_log::LogRoutes::new(false),
            supervisor: std::sync::Arc::new(ferrobase_packages::supervisor::NoSupervisor),
            convert: convert_service(),
        },
    };
    let instance = tokio::time::timeout(HANG_GUARD, Instance::open(spec)).await.expect("the open ends").expect("an open").instance;
    let access = common::token_for(data.path(), "shardroot");
    common::auth_json(data.path(), &["set-superuser", "--user", "shardroot@example.test", "--on"], "");

    let mut answers = Vec::new();
    for body in [json!({"requireMfa": false, "dryRun": true}), json!({"requireMfa": false})] {
        let mut request = axum::http::Request::builder()
            .method("PUT")
            .uri("/api/ferrobase/v1/operator/mfa")
            .header("authorization", format!("Bearer {access}"))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.to_string()))
            .expect("a request");
        let peer: std::net::SocketAddr = "127.0.0.1:5000".parse().expect("an address");
        request.extensions_mut().insert(axum::extract::ConnectInfo(peer));
        let answer = tokio::time::timeout(HANG_GUARD, tower::ServiceExt::oneshot(instance.router(), request))
            .await
            .expect("an answer before the guard")
            .expect("an answer");
        let status = answer.status().as_u16();
        let bytes = axum::body::to_bytes(answer.into_body(), usize::MAX).await.expect("a body");
        answers.push((status, serde_json::from_slice(&bytes).expect("JSON")));
    }
    let closed = tokio::time::timeout(HANG_GUARD, instance.close(1001)).await.expect("the close ends");
    assert!(closed.is_ok(), "{closed:?}");
    answers.try_into().expect("two answers")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_mfa_write_of_a_shard_org_keeps_its_rule() {
    for (status, body) in shard_put_mfa("FERROBASE_REQUIRE_MFA=true\n").await {
        assert_eq!((status, code(&body)), (403, "shard_level_key"), "{body}");
    }
    let [dry, written] = shard_put_mfa("").await;
    assert_eq!(dry, (200, json!({"requireMfa": false, "dryRun": true})));
    assert_eq!(written, (200, json!({"requireMfa": false, "dryRun": false})));
}
