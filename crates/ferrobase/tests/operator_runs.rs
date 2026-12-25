//! The run routes of the v1 API (plan G16 PR 2, Task 7): the long-poll, the list, the visibility of a run and the marks
//! at the start. A run is made by the test route `POST operator/_test/runs`. The clock is a `TestClock` and a test waits
//! on the gauge of the `RunBoard`: no test waits on real time.
//!
//! Test rules: no sleep, no poll with a deadline, no bound on elapsed time. `HANG_GUARD` is a failure path only.
use std::collections::BTreeSet;
use std::future::Future;

use ferrobase::operator_http::{POLL_WAIT, mark_at_start};
use ferrobase_data::operator_runs::{NewRun, RunCredential, RunLinks, RunState};
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::{Value, json};

use crate::common::operator_scene::{Answer, Limits, OperatorScene, patch, refusal};
use crate::common::start_app;
use crate::remote_support::{RemoteApp, request};

/// The end of `future`, or a failure when it does not come.
async fn guarded<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(HANG_GUARD, future).await.expect("the step ends before the guard")
}

/// A new running run of `group` by `bearer`; its id.
async fn new_run(scene: &OperatorScene, bearer: &str, group: &str) -> String {
    let body = json!({"group": group, "fn": "test_run", "state": "running"});
    let (status, _, row) = scene.send("POST", "operator/_test/runs", Some(bearer), &[], Some(&body)).await;
    assert_eq!(status, 200, "{row}");
    row["id"].as_str().expect("an id").to_string()
}

async fn step(scene: &OperatorScene, bearer: &str, id: &str, step: &str) {
    let answer = scene.send("POST", &format!("operator/_test/runs/{id}"), Some(bearer), &[], Some(&json!({"step": step}))).await;
    assert_eq!(answer.0, 200, "{}", answer.2);
}

async fn get(scene: &OperatorScene, bearer: &str, path: &str) -> Answer {
    scene.send("GET", &format!("operator/{path}"), Some(bearer), &[], None).await
}

/// Waits until `count` polls wait.
async fn waiting(scene: &OperatorScene, count: usize) {
    let mut gauge = scene.board.waiting();
    guarded(gauge.wait_for(|now| *now == count)).await.expect("the board lives");
}

fn rev(answer: &Answer) -> Value {
    assert_eq!(answer.0, 200, "{}", answer.2);
    answer.2["rev"].clone()
}

/// The ids of the page of a list answer, in order.
fn ids(answer: &Answer) -> Vec<String> {
    assert_eq!(answer.0, 200, "{}", answer.2);
    answer.2["runs"].as_array().expect("a list").iter().map(|run| run["id"].as_str().expect("an id").to_string()).collect()
}

#[tokio::test]
async fn a_poll_with_no_since_or_an_older_rev_answers_at_once() {
    let scene = OperatorScene::start().await;
    let (root, signed) = scene.superuser().await;
    let id = new_run(&scene, &signed.access_token, "backups").await;
    let answer = get(&scene, &signed.access_token, &format!("runs/{id}")).await;
    assert_eq!(rev(&answer), json!(1));
    let row = &answer.2;
    assert_eq!(
        (&row["id"], &row["group"], &row["fn"], &row["actor"], &row["credential"], &row["state"]),
        (&json!(id), &json!("backups"), &json!("test_run"), &json!(root.id), &json!("session"), &json!("running"))
    );
    assert_eq!(rev(&get(&scene, &signed.access_token, &format!("runs/{id}?since=0")).await), json!(1));
}

#[tokio::test]
async fn a_poll_answers_when_the_run_changes() {
    let scene = OperatorScene::start().await;
    let (_, signed) = scene.superuser().await;
    let bearer = signed.access_token.as_str();
    let id = new_run(&scene, bearer, "backups").await;
    let other = new_run(&scene, bearer, "backups").await;
    let path = format!("runs/{id}?since=1");
    let (answer, ()) = tokio::join!(get(&scene, bearer, &path), async {
        waiting(&scene, 1).await;
        // A change of another run wakes the poll, and the poll waits again.
        step(&scene, bearer, &other, "other").await;
        step(&scene, bearer, &id, "x").await;
    });
    assert_eq!((rev(&answer), &answer.2["step"]), (json!(2), &json!("x")));
    assert_eq!(*scene.board.waiting().borrow(), 0);
}

#[tokio::test]
async fn a_poll_answers_the_same_row_at_the_bound() {
    let scene = OperatorScene::start().await;
    let (_, signed) = scene.superuser().await;
    let bearer = signed.access_token.as_str();
    let id = new_run(&scene, bearer, "backups").await;
    let path = format!("runs/{id}?since=1");
    let (answer, ()) = tokio::join!(get(&scene, bearer, &path), async {
        waiting(&scene, 1).await;
        scene.auth.clock().advance(POLL_WAIT);
    });
    assert_eq!(rev(&answer), json!(1));
    assert_eq!(*scene.board.waiting().borrow(), 0);
}

#[tokio::test]
async fn a_change_between_the_read_and_the_wait_is_not_lost() {
    let scene = OperatorScene::start().await;
    let (_, signed) = scene.superuser().await;
    let bearer = signed.access_token.as_str();
    let id = new_run(&scene, bearer, "backups").await;
    let (held, release) = scene.board.hold_after_read_for_tests();
    let path = format!("runs/{id}?since=1");
    let (answer, ()) = tokio::join!(get(&scene, bearer, &path), async {
        guarded(held).await.expect("the poll holds after its read");
        step(&scene, bearer, &id, "x").await;
        release.send(()).expect("the poll waits on the gate");
    });
    assert_eq!(rev(&answer), json!(2), "no move of the clock");
}

#[tokio::test]
async fn a_dropped_poll_gives_its_places_back() {
    let scene = OperatorScene::start_limited(patch(), Limits { in_flight: Some(1), max_waiting: Some(1) }).await;
    let (_, signed) = scene.superuser().await;
    let bearer = signed.access_token.as_str();
    let id = new_run(&scene, bearer, "backups").await;
    let path = format!("runs/{id}?since=1");
    tokio::select! {
        answer = get(&scene, bearer, &path) => panic!("the poll ended: {}", answer.2),
        () = waiting(&scene, 1) => {}
    }
    waiting(&scene, 0).await;
    assert_eq!(rev(&get(&scene, bearer, &format!("runs/{id}")).await), json!(1), "the place of the credential is free");
}

#[tokio::test]
async fn polls_count_in_the_credential_limit() {
    let scene = OperatorScene::start_limited(patch(), Limits { in_flight: Some(2), max_waiting: None }).await;
    let (_, signed) = scene.superuser().await;
    let (_, other) = scene.superuser().await;
    let bearer = signed.access_token.as_str();
    let id = new_run(&scene, bearer, "backups").await;
    let path = format!("runs/{id}?since=1");
    let (first, second, ()) = tokio::join!(get(&scene, bearer, &path), get(&scene, bearer, &path), async {
        waiting(&scene, 2).await;
        let third = get(&scene, bearer, &format!("runs/{id}")).await;
        assert_eq!(refusal(&third), (429, "rate_limited"));
        let free = get(&scene, &other.access_token, &format!("runs/{id}")).await;
        assert_eq!(rev(&free), json!(1), "another credential");
        scene.auth.clock().advance(POLL_WAIT);
    });
    assert_eq!((rev(&first), rev(&second)), (json!(1), json!(1)));
}

#[tokio::test]
async fn beyond_the_waiting_cap_a_poll_is_busy() {
    let scene = OperatorScene::start_limited(patch(), Limits { in_flight: None, max_waiting: Some(1) }).await;
    let (_, signed) = scene.superuser().await;
    let bearer = signed.access_token.as_str();
    let id = new_run(&scene, bearer, "backups").await;
    let path = format!("runs/{id}?since=1");
    let (first, ()) = tokio::join!(get(&scene, bearer, &path), async {
        waiting(&scene, 1).await;
        let second = get(&scene, bearer, &path).await;
        assert_eq!(refusal(&second), (503, "server_busy"));
        assert_eq!(second.1.get("retry-after").and_then(|value| value.to_str().ok()), Some("1"));
        // A poll that does not wait takes no place.
        assert_eq!(rev(&get(&scene, bearer, &format!("runs/{id}")).await), json!(1));
        scene.auth.clock().advance(POLL_WAIT);
    });
    assert_eq!(rev(&first), json!(1));
}

#[tokio::test]
async fn a_run_is_read_by_its_actor_a_superuser_and_its_group() {
    let scene = OperatorScene::start().await;
    let (_, root) = scene.superuser().await;
    let (_, member) = scene.user("member").await;
    let (_, owner) = scene.user("owner").await;
    let backups = new_run(&scene, &root.access_token, "backups").await;
    let restore = new_run(&scene, &root.access_token, "restore").await;
    let own = new_run(&scene, &owner.access_token, "restore").await;

    assert_eq!(rev(&get(&scene, &member.access_token, &format!("runs/{backups}")).await), json!(1), "the group");
    assert_eq!(rev(&get(&scene, &owner.access_token, &format!("runs/{own}")).await), json!(1), "the actor");
    assert_eq!(rev(&get(&scene, &root.access_token, &format!("runs/{own}")).await), json!(1), "a superuser");
    for (bearer, id) in [(&owner, &backups), (&owner, &restore), (&member, &restore), (&member, &own)] {
        let answer = get(&scene, &bearer.access_token, &format!("runs/{id}")).await;
        assert_eq!(refusal(&answer), (404, "not_found"), "{id}");
        // A poll of a run that the caller cannot read ends at once, with the same answer.
        let answer = get(&scene, &bearer.access_token, &format!("runs/{id}?since=1")).await;
        assert_eq!(refusal(&answer), (404, "not_found"), "{id}");
    }
    let listed = |answer: Answer| ids(&answer).into_iter().collect::<BTreeSet<_>>();
    assert_eq!(listed(get(&scene, &member.access_token, "runs").await), BTreeSet::from([backups.clone()]));
    assert_eq!(listed(get(&scene, &owner.access_token, "runs").await), BTreeSet::from([own.clone()]));
    assert_eq!(listed(get(&scene, &root.access_token, "runs").await), BTreeSet::from([backups, restore, own]));
}

#[tokio::test]
async fn the_list_pages_newest_first() {
    let scene = OperatorScene::start().await;
    let (_, signed) = scene.superuser().await;
    let bearer = signed.access_token.as_str();
    let first = new_run(&scene, bearer, "backups").await;
    let second = new_run(&scene, bearer, "restore").await;
    let third = new_run(&scene, bearer, "backups").await;

    let page = get(&scene, bearer, "runs?limit=2").await;
    assert_eq!(ids(&page), [third.clone(), second.clone()]);
    assert_eq!(page.2["next"], json!(second));
    let page = get(&scene, bearer, &format!("runs?limit=2&before={second}")).await;
    assert_eq!(ids(&page), std::slice::from_ref(&first));
    assert_eq!(page.2["next"], Value::Null);
    assert_eq!(ids(&get(&scene, bearer, "runs?group=backups").await), [third, first]);
    assert_eq!(ids(&get(&scene, bearer, "runs?limit=100").await).len(), 3);
    let long = "a".repeat(65);
    for query in ["limit=0", "limit=101", "limit=x", "group=nope", "since=1", "limit=1&limit=2", &format!("before={long}")] {
        let answer = get(&scene, bearer, &format!("runs?{query}")).await;
        assert_eq!(refusal(&answer), (400, "invalid_request"), "{query}");
    }
}

#[tokio::test]
async fn an_unknown_run_is_not_found_and_a_bad_since_is_invalid() {
    let scene = OperatorScene::start().await;
    let (_, signed) = scene.superuser().await;
    let bearer = signed.access_token.as_str();
    let id = new_run(&scene, bearer, "backups").await;
    for unknown in ["01J0000000000000000000000".to_string(), "a".repeat(65), "%FF".to_string()] {
        let answer = get(&scene, bearer, &format!("runs/{unknown}")).await;
        assert_eq!(refusal(&answer), (404, "not_found"), "{unknown}");
    }
    for query in ["since=-1", "since=x", "since=", "since=1&since=2", "limit=1"] {
        let answer = get(&scene, bearer, &format!("runs/{id}?{query}")).await;
        assert_eq!(refusal(&answer), (400, "invalid_request"), "{query}");
    }
}

#[tokio::test]
async fn on_a_read_only_database_the_start_marking_writes_one_warn_line() {
    let scene = OperatorScene::start().await;
    let database = scene.auth.database();
    let new = NewRun {
        group: "backups".to_string(),
        function: "test_run".to_string(),
        actor: "system".to_string(),
        credential: RunCredential::System,
        state: RunState::Running,
        links: RunLinks::default(),
    };
    let id = scene.board.begin(database, new).expect("a run").id;
    let warnings = |scene: &OperatorScene| {
        let all = scene.all_lines().into_iter().filter(|line| line.level == tracing::Level::WARN);
        all.filter(|line| line.field("event").is_some_and(|event| event.starts_with("operator_run"))).collect::<Vec<_>>()
    };

    guarded(database.enter_read_only()).await.expect("read-only");
    mark_at_start(database).expect("the start goes on");
    let lines = warnings(&scene);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0].field("event"), Some("operator_runs_not_marked"));
    assert_eq!(database.run(&id).expect("a read").expect("the run").state, RunState::Running);

    database.leave_read_only();
    mark_at_start(database).expect("the marking");
    assert_eq!(database.run(&id).expect("a read").expect("the run").state, RunState::Interrupted);
    let lines = warnings(&scene);
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!((lines[1].field("event"), lines[1].field("run")), (Some("operator_run_interrupted"), Some(id.as_str())));
}

/// The wiring of `serve`: a run that a stop left active is `interrupted` after the next start.
#[test]
fn a_restart_marks_the_runs_left_active() {
    let started = RemoteApp::start();
    let session = started.sign_in("opruns");
    let body = json!({"group": "backups", "fn": "test_run", "state": "running"});
    let (status, run) = request(started.url(), "POST", "/api/ferrobase/v1/operator/_test/runs", Some(&session.access), Some(&body));
    assert_eq!(status, 200, "{run}");
    let path = format!("/api/ferrobase/v1/operator/runs/{}", run["id"].as_str().expect("an id"));

    // The first server stops before the second one opens the data directory.
    let RemoteApp { app, data, server } = started;
    drop(server);
    let server = start_app(app.path(), data.path());
    let (status, run) = request(&server.url, "GET", &path, Some(&session.access), None);
    assert_eq!(status, 200, "{run}");
    assert_eq!((&run["state"], &run["error"], &run["rev"]), (&json!("interrupted"), &json!("interrupted"), &json!(2)));
}
