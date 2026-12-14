//! The hook for the control ops of another part of the server (1e-6 ruling 21): an op that is not in `OPS` and that the
//! hook names goes to the hook; each other unknown op keeps its answer; the version check stays before it.
use std::sync::Arc;

use ferrobase_auth::{
    control::{self, ControlRequest, ExtraFuture, ExtraOps},
    service::Actor,
    test_support::{SettingsPatch, TestAuth},
};
use serde_json::{Value, json};

struct Probe;

impl ExtraOps for Probe {
    fn names(&self) -> &'static [&'static str] {
        &["probe.echo"]
    }

    fn run<'a>(&'a self, _actor: &'a Actor, op: &'a str, args: Value) -> ExtraFuture<'a> {
        Box::pin(async move { Ok(json!({"op": op, "args": args})) })
    }
}

struct Clash;

impl ExtraOps for Clash {
    fn names(&self) -> &'static [&'static str] {
        &["ping"]
    }

    fn run<'a>(&'a self, _actor: &'a Actor, _op: &'a str, _args: Value) -> ExtraFuture<'a> {
        Box::pin(async { Ok(json!({"clash": true})) })
    }
}

fn request(v: u32, op: &str) -> ControlRequest {
    let args = if op == "ping" { json!({}) } else { json!({"x": 1}) };
    serde_json::from_value(json!({"v": v, "op": op, "args": args})).expect("a request")
}

fn actor() -> Actor {
    Actor::Cli { uid: control::own_uid() }
}

/// X1: the hook gets its op; another unknown op keeps its answer; a second hook is ignored.
#[tokio::test]
async fn the_hook_runs_its_own_ops_only() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let before = control::dispatch(auth.auth(), &actor(), request(1, "probe.echo")).await;
    assert_eq!(before["error"]["code"], "unknown_op", "no hook yet: {before}");
    assert!(auth.auth().set_extra_ops(Arc::new(Probe)));
    let echoed = control::dispatch(auth.auth(), &actor(), request(1, "probe.echo")).await;
    assert_eq!(echoed["ok"], true, "{echoed}");
    assert_eq!(echoed["result"], json!({"op": "probe.echo", "args": {"x": 1}}));
    let other = control::dispatch(auth.auth(), &actor(), request(1, "probe.other")).await;
    assert_eq!(other["ok"], false, "{other}");
    assert_eq!(other["error"]["code"], "unknown_op");
    assert!(!auth.auth().set_extra_ops(Arc::new(Probe)), "a second call is ignored");
    // An op of the core list is never taken over by the hook.
    let ping = control::dispatch(auth.auth(), &actor(), request(1, "ping")).await;
    assert_eq!(ping["ok"], true, "{ping}");
    assert!(ping["result"]["clash"].is_null(), "{ping}");
}

/// A hook that names an op of `OPS` is refused.
#[tokio::test]
async fn a_hook_cannot_name_a_core_op() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    assert!(!auth.auth().set_extra_ops(Arc::new(Clash)));
    let ping = control::dispatch(auth.auth(), &actor(), request(1, "ping")).await;
    assert!(ping["result"]["clash"].is_null(), "{ping}");
}

/// X2: a request of version 2 gets the version answer, and the hook is not reached.
#[tokio::test]
async fn the_version_check_comes_before_the_hook() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    assert!(auth.auth().set_extra_ops(Arc::new(Probe)));
    let answer = control::dispatch(auth.auth(), &actor(), request(2, "probe.echo")).await;
    assert_eq!(answer["error"]["code"], "unsupported_version", "{answer}");
}

/// The op also works on the socket, with the peer check of the socket.
#[tokio::test]
async fn the_hook_works_on_the_socket() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    assert!(auth.auth().set_extra_ops(Arc::new(Probe)));
    let answer = auth.control(&json!({"v": 1, "op": "probe.echo", "args": {"y": 2}})).await;
    assert_eq!(answer["result"]["args"], json!({"y": 2}), "{answer}");
}
