//! The auth routes with a parameter in their path (`/sessions/{id}`, `/admin/users/{id}`, `/open/{page}`, ...) in
//! `ferrobase dev`. The dev router sends `/api/auth/{*rest}` to the auth router; the auth router must not see the
//! parameter `rest` of that outer route, or its `Path<String>` extractors refuse each request. `dev` and `serve` answer
//! each of these requests with the same status and code, for each method. The routes come from the auth router itself
//! (the paths of its `Debug` form), not from a hand list; each path of the route table `ROUTES` must be among them. Each
//! wait is on an answer; `HANG_GUARD` is a failure.
use crate::common;
use crate::dev;

use std::{collections::BTreeSet, path::Path};

use axum::{
    body::Body,
    http::{Method, Request, header},
};
use dev::{Harness, repo};
use ferrobase_auth::http::ROUTES;
use ferrobase_sync::test_support::HANG_GUARD;
use serde_json::Value;

/// A ULID that names no user (the id of the repro of G74).
const NO_USER: &str = "01MAG2D0C9RVRKF78Z6EA83274";
/// A session id (22 characters of base64url) that names no session.
const NO_SESSION: &str = "AAAAAAAAAAAAAAAAAAAAAA";
/// A page of `/open/{page}`: it answers only with `auth.app` set ([`APP`]).
const PAGE: &str = "reset";
/// The hand-off to a native app, set in `dev` and in `serve`: `/open/{page}` answers with it.
const APP: [(&str, &str); 2] = [("auth.app.scheme", "tinycld"), ("auth.app.link", "tinycld://a/{page}?server={server}")];

/// One request: the method, the path, and whether it carries the bearer of a member.
#[derive(Debug, Clone)]
struct Case {
    /// The path of the route, with its parameters.
    template: String,
    method: Method,
    path: String,
    bearer: bool,
}

fn label(case: &Case) -> String {
    format!("{} {} (bearer: {})", case.method, case.path, case.bearer)
}

/// Each path of `router` with a parameter, from its `Debug` form (axum prints each path of a route as a quoted text).
fn param_paths(router: &axum::Router) -> BTreeSet<String> {
    let text = format!("{router:?}");
    text.split('"')
        .skip(1)
        .step_by(2)
        .filter(|part| part.starts_with("/api/auth/") && part.contains('{') && !part.contains("{*"))
        .map(ToString::to_string)
        .collect()
}

/// The values of the parameter of `template`: a page name for `{page}`, else a ULID and a session id (the two forms of an
/// id of an auth route). One value of each form keeps the count of requests far below the limit of class G.
fn values_for(template: &str) -> &'static [&'static str] {
    if template.contains("{page}") { &[PAGE] } else { &[NO_USER, NO_SESSION] }
}

/// `template` with each `{name}` replaced by `value`.
fn fill(template: &str, value: &str) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let end = rest[start..].find('}').map_or(rest.len(), |at| start + at + 1);
        out.push_str(value);
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// The methods that each request is sent with: each method of an auth route, and the answer of a method that a path
/// does not have is compared too.
const METHODS: [Method; 5] = [Method::GET, Method::POST, Method::PUT, Method::PATCH, Method::DELETE];

/// The requests for each route with a parameter of the auth router `api`: each method of [`METHODS`], each value of
/// [`values_for`], with and without a bearer.
fn cases_of(api: &axum::Router) -> (BTreeSet<String>, Vec<Case>) {
    let paths = param_paths(api);
    // A change of the `Debug` form must not drop a route without a failure: each path with a parameter of the route
    // table is in the set, and so is the page route, which the table does not list.
    let table: BTreeSet<String> =
        ROUTES.iter().filter(|route| route.path.contains('{')).map(|route| format!("/api/auth{}", route.path)).collect();
    let missing: Vec<&String> = table.iter().filter(|path| !paths.contains(*path)).collect();
    assert!(missing.is_empty(), "the router's Debug form has not these paths of ROUTES: {missing:?}; it has {paths:?}");
    assert!(paths.contains("/api/auth/open/{page}"), "{paths:?}");
    let mut cases = Vec::new();
    for template in &paths {
        for method in &METHODS {
            for value in values_for(template) {
                for bearer in [false, true] {
                    cases.push(Case { template: template.clone(), method: method.clone(), path: fill(template, value), bearer });
                }
            }
        }
    }
    (paths, cases)
}

/// The status and the error code (empty with none) of an answer.
fn status_and_code(status: u16, body: &[u8]) -> (u16, String) {
    let body: Value = serde_json::from_slice(body).unwrap_or_default();
    (status, body["error"]["code"].as_str().unwrap_or_default().to_string())
}

/// A dev session on the example app, the bearer of its member `alice`, and the requests of each auth route with a
/// parameter.
async fn dev_session() -> (Harness, String, BTreeSet<String>, Vec<Case>) {
    let h = Harness::start(&repo().join("example"), &[], |options| {
        options.settings.auth.set.extend(APP.iter().map(|(key, value)| ((*key).to_string(), (*value).to_string())));
    })
    .await;
    let data = h.data.clone();
    let token = ferrobase_log::spawn_blocking(move || common::token_for(&data, "alice")).await.unwrap();
    let (paths, cases) = cases_of(&h.api);
    (h, token, paths, cases)
}

/// The answer of the whole dev router (through `/api/auth/{*rest}`) to `case`.
async fn dev_answer(h: &Harness, token: &str, case: &Case) -> (u16, String) {
    let mut request = Request::builder().method(case.method.clone()).uri(&case.path).header(header::CONTENT_TYPE, "application/json");
    if case.bearer {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let response = h.request(request.body(Body::from("{}")).unwrap()).await;
    let status = response.status().as_u16();
    let bytes = tokio::time::timeout(HANG_GUARD, axum::body::to_bytes(response.into_body(), 1 << 20))
        .await
        .expect("no body within the hang guard")
        .unwrap();
    status_and_code(status, &bytes)
}

/// The answers of `serve` of the example app to each of `cases`, in order, with the bearer of its member `alice`.
fn serve_answers(cases: &[Case]) -> Vec<(u16, String)> {
    let data = ferrobase_testlog::private_tempdir();
    let set: Vec<String> = APP.iter().flat_map(|(key, value)| ["--set".to_string(), format!("{key}={value}")]).collect();
    let set: Vec<&str> = set.iter().map(String::as_str).collect();
    let server = common::start_app_with(Path::new(common::EXAMPLE), data.path(), &set);
    let token = common::token_for(data.path(), "alice");
    let agent = ureq::AgentBuilder::new().timeout(HANG_GUARD).build();
    cases
        .iter()
        .map(|case| {
            let mut request =
                agent.request(case.method.as_str(), &format!("{}{}", server.url, case.path)).set("Content-Type", "application/json");
            if case.bearer {
                request = request.set("Authorization", &format!("Bearer {token}"));
            }
            let response = match request.send_string("{}") {
                Ok(response) => response,
                Err(ureq::Error::Status(_, response)) => response,
                Err(error) => panic!("{}: {error}", label(case)),
            };
            let status = response.status();
            let mut bytes = Vec::new();
            std::io::Read::read_to_end(&mut response.into_reader(), &mut bytes).unwrap();
            status_and_code(status, &bytes)
        })
        .collect()
}

/// The repro of G74: the password reset of a user with no bearer is 401 `invalid_token` in `dev`, as in `serve`, not
/// 400 `invalid_request` for the id.
#[tokio::test]
async fn dev_reads_the_id_of_an_admin_user_path() {
    let (h, token, _, _) = dev_session().await;
    let case = Case {
        template: String::new(),
        method: Method::POST,
        path: format!("/api/auth/admin/users/{NO_USER}/password-reset"),
        bearer: false,
    };
    assert_eq!(dev_answer(&h, &token, &case).await, (401, "invalid_token".to_string()));
}

/// Each auth route with a parameter answers in `dev` as in `serve`: the same status and code for each request.
#[tokio::test]
async fn dev_and_serve_answer_each_auth_path_alike() {
    let (h, token, paths, cases) = dev_session().await;
    let mut dev = Vec::new();
    for case in &cases {
        dev.push(dev_answer(&h, &token, case).await);
    }
    let sent = cases.clone();
    let serve = ferrobase_log::spawn_blocking(move || serve_answers(&sent)).await.unwrap();
    let differ: Vec<String> = cases
        .iter()
        .zip(dev.iter().zip(&serve))
        .filter(|(_, (dev, serve))| dev != serve)
        .map(|(case, (dev, serve))| format!("{}: dev {dev:?}, serve {serve:?}", label(case)))
        .collect();
    assert!(differ.is_empty(), "{} of {} requests differ:\n{}", differ.len(), cases.len(), differ.join("\n"));
    // A limit that refused requests (429) would make the two servers alike without a test of the routes.
    assert!(serve.iter().all(|(status, _)| *status != 429), "serve answered 429: {serve:?}");
    // Each path is a route of `serve`: one of its requests is no 404 and no 405 (the answer of a path with no route).
    let routed: BTreeSet<&String> =
        cases.iter().zip(&serve).filter(|(_, (status, _))| *status != 404 && *status != 405).map(|(case, _)| &case.template).collect();
    let unrouted: Vec<&String> = paths.iter().filter(|path| !routed.contains(path)).collect();
    assert!(unrouted.is_empty(), "no request reached these routes in serve: {unrouted:?}");
}
