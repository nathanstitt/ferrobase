//! The bearer check of a Rust package route on a real auth service (plan mail-2, Task 1d, fix round 1): the write of a
//! checked caller carries its impersonation mark (`PackageContext::as_caller`), and the refusals that a served test cannot
//! reach without a hook (a disabled user whose sessions did not end, an access token past its end).
//!
//! Test rules: no sleep, no poll, no time bound, no random input. Time moves only on the test clock of the auth service.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use axum::http::header::AUTHORIZATION;
use axum::http::{HeaderMap, HeaderValue};
use ferrobase_auth::test_support::{SettingsPatch, TestAuth};
use ferrobase_data::package_scope::{PackageDb, PackageScope};
use ferrobase_data::{NoServerCode, PackageAccess, PackageName, Peers, Row, ServerCode, Value, WriteError, test_id};
use ferrobase_js::{PackageSecretError, PackageSecrets, ScopeNeed};
use ferrobase_packages::package_auth::{BearerCaller, BearerRefusal, PackageAuth};
use ferrobase_packages::package_data::{DataError, DataOp, DataParts};
use ferrobase_packages::rust_package::PackageContext;
use zeroize::Zeroizing;

struct NoSecrets;

impl PackageSecrets for NoSecrets {
    fn get(&self, _package: &PackageName, _key: &str) -> Result<Option<Zeroizing<String>>, PackageSecretError> {
        Ok(None)
    }
}

/// A context of `demo` (the app package of the auth test service, with `demo/notes` that each user may write) on the
/// database of `auth`, with its data parts and its auth handle.
fn context(auth: &TestAuth) -> PackageContext {
    let database = auth.database().clone();
    let demo = PackageName::parse("demo").expect("a name");
    let access = Arc::new(PackageAccess::new(BTreeMap::from([(demo.clone(), Peers::default())])));
    let scope = PackageScope { package: demo.clone(), private_tables: BTreeSet::new(), access: access.clone() };
    PackageContext::new(
        demo,
        PackageDb::new(database.clone(), scope),
        Arc::new(|| None),
        BTreeMap::new(),
        Arc::new(NoSecrets),
        BTreeMap::new(),
    )
    .with_data(DataParts {
        database,
        access,
        code: Arc::new(|| Some(Arc::new(NoServerCode) as Arc<dyn ServerCode>)),
        entries: Arc::new(|| None),
        files: None,
    })
    .with_auth(PackageAuth::new(auth.auth().clone()))
}

fn bearer(token: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, HeaderValue::from_str(&format!("Bearer {token}")).expect("a header value"));
    headers
}

async fn caller(cx: &PackageContext, token: &str, needed: ScopeNeed) -> Result<BearerCaller, BearerRefusal> {
    cx.auth().expect("the auth handle").verify_bearer(&bearer(token), needed).await
}

/// The insert of the note `name` through `as_caller` of `caller`.
async fn try_note(cx: &PackageContext, caller: &BearerCaller, name: &str) -> Result<Row, DataError> {
    let data = cx.as_caller(caller).expect("the data handle");
    let row: Row = [("id".to_owned(), Value::Text(test_id(name))), ("title".to_owned(), Value::Text(name.to_owned()))].into();
    ferrobase_spawn::spawn_blocking(move || data.insert("demo/notes", row)).await.expect("the write ends")
}

/// Writes the note `name` through `as_caller` of `caller`.
async fn write_note(cx: &PackageContext, caller: &BearerCaller, name: &str) -> Row {
    try_note(cx, caller, name).await.unwrap_or_else(|error| panic!("the write of {name}: {error:?}"))
}

/// F4: the handle of an API token with `read` only refuses each write with `Scope` (`insufficient_scope`), also when the
/// route checked the token for a read; the batch and the `batch_also` paths too. The twins: a token with `write` writes,
/// and a caller of a sign-in (no scopes) writes.
#[tokio::test]
async fn a_read_only_token_handle_may_not_write() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let cx = context(&auth);
    let user = auth.make_user("member").await;

    let read = auth.api_token(&user, &["read"]).await;
    let reader = caller(&cx, &read, ScopeNeed::Read).await.expect("a read-only token on a GET");
    let refused = try_note(&cx, &reader, "read-only").await.expect_err("a write of a read-only token");
    assert_eq!((refused.code(), &refused), ("insufficient_scope", &DataError::Scope));
    let data = cx.as_caller(&reader).expect("the data handle");
    let batch = ferrobase_spawn::spawn_blocking(move || {
        let ops = vec![DataOp::Delete { collection: "demo/notes".into(), id: test_id("none"), version: None }];
        let batch = data.batch(ops.clone());
        let also = data.batch_also(ops, |_| Ok(Ok::<(), ()>(())));
        (batch.map(drop), also.map(drop))
    })
    .await
    .expect("the writes end");
    assert_eq!(batch, (Err(DataError::Scope), Err(DataError::Scope)));

    let write = auth.api_token(&user, &["write"]).await;
    let writer = caller(&cx, &write, ScopeNeed::Write).await.expect("a token with write");
    write_note(&cx, &writer, "written").await;
    let session = auth.sign_in(&user).await.access_token;
    let own = caller(&cx, &session, ScopeNeed::Read).await.expect("a caller of a sign-in");
    write_note(&cx, &own, "own").await;
}

/// The rows of `_impersonation_commits`: (session, actor, user).
fn marks(auth: &TestAuth) -> Vec<(String, String, String)> {
    auth.database()
        .auth_read(|conn| {
            conn.prepare("SELECT session, actor, user FROM _impersonation_commits ORDER BY seq")?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                .collect()
        })
        .expect("the marks")
}

/// F1: the write of an impersonated caller through `as_caller` makes its row of `_impersonation_commits` (the session,
/// the actor, the target). The twin: the write of a caller of a sign-in makes no row.
#[tokio::test]
async fn the_write_of_an_impersonated_caller_is_marked() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let cx = context(&auth);
    let target = auth.make_user("member").await;
    let actor = auth.make_superuser().await;

    let signed = auth.sign_in(&target).await;
    let own = caller(&cx, &signed.access_token, ScopeNeed::ReadWrite).await.expect("a caller of a sign-in");
    assert!(own.mark().is_none());
    write_note(&cx, &own, "own").await;
    assert!(marks(&auth).is_empty(), "the twin: a sign-in writes no mark");

    let impersonation = auth.impersonation_session(&target, &actor).await;
    let acting = caller(&cx, &impersonation.access_token, ScopeNeed::ReadWrite).await.expect("an impersonated caller");
    assert_eq!(acting.user().id.as_str(), target.id);
    assert!(acting.mark().is_some());
    write_note(&cx, &acting, "acted").await;
    assert_eq!(marks(&auth), vec![(impersonation.session, actor.id, target.id)]);
}

/// F2: a user who is disabled while the worker that ends the sessions failed: the session is live and the bearer is 403
/// `user_disabled`; the recheck of a caller of before is refused as a JS route refuses it (401 `session_ended`). The
/// twin: the same token before the disable.
#[tokio::test]
async fn a_disabled_user_is_403_user_disabled() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let cx = context(&auth);
    let user = auth.make_user("member").await;
    let token = auth.sign_in(&user).await.access_token;
    let held = caller(&cx, &token, ScopeNeed::Read).await.expect("the twin: a live user");
    assert_eq!(held.recheck().await, Ok(()));

    auth.auth().fail_next_user_change();
    let (database, id) = (auth.database().clone(), user.id.clone());
    ferrobase_spawn::spawn_blocking(move || {
        database.system_write(Vec::new(), move |tx| {
            tx.execute("UPDATE users SET disabled = 1 WHERE id = ?1", [&id])?;
            Ok::<(), WriteError>(())
        })
    })
    .await
    .expect("the write ends")
    .expect("the disable is written");
    auth.user_changes_settled().await;

    let refusal = caller(&cx, &token, ScopeNeed::Read).await.expect_err("a disabled user");
    assert_eq!((refusal.status(), refusal.code()), (403, "user_disabled"));
    let gone = held.recheck().await.expect_err("the recheck of a disabled user");
    assert_eq!((gone.status(), gone.code()), (401, "session_ended"));
}

/// F3: an access token past its end is 401 `token_expired`. The twin: the same token before the clock moves.
#[tokio::test]
async fn an_expired_token_is_401_token_expired() {
    let auth = TestAuth::start(SettingsPatch::default()).await;
    let cx = context(&auth);
    let user = auth.make_user("member").await;
    let token = auth.sign_in(&user).await.access_token;
    assert!(caller(&cx, &token, ScopeNeed::Read).await.is_ok(), "the twin: a token in its life");
    auth.clock().advance(Duration::from_secs(24 * 60 * 60));
    let refusal = caller(&cx, &token, ScopeNeed::Read).await.expect_err("an expired token");
    assert_eq!((refusal.status(), refusal.code()), (401, "token_expired"));
}
