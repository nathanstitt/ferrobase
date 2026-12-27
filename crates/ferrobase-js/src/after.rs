//! `after` hooks (docs/specs/2026-12-06-js-runtime-3-design.md, sections 7.4, 7.5, 7.7 and 9.4; plan g88).
//!
//! The commit of a record write stores one row of `_jobs` (kind `after`) for each run, in its own transaction
//! (`ferrobase_data::AfterSet`, which the pool publishes). The after runner, a second instance of the job runner
//! (`Jobs` of the kind `After`), claims those rows only, and runs each one as a top-level call on a place of the class
//! `After`, with the job backoff: a run that fails, times out or is cut runs again, up to the job attempts, and then
//! stays `failed`. This module reads a claimed row back (`AfterRun::of_row`) and makes the context of its run.
//!
//! An `after` hook starts a new hook chain (plan 2, E7): its writes are at the depth of the commit that fired it plus
//! 1, with the collection of the change added to the chain; a commit at or above the hook depth limit stores no row.
use ferrobase_data::{ClaimedJob, CollectionName, HookAuthority, HookRef, Operation, Origin, PackageName, SessionKindValue, WriteSource};
use serde::de::IgnoredAny;
use serde_json::{Map, Value, json};

use crate::shared::CallError;

/// The field of the context of an `after` run that holds the ULID of its ids (`AfterRun::input_text`). The name is
/// also in `runCall` of `server_module.js`, which removes the field before the hook runs: a change here must change both.
pub(crate) const IDS_FIELD: &str = "__afterIds";

/// One claimed `after` row, read back and checked (C8 of g88: each stored text that the runner does not know fails
/// the row closed).
#[derive(Debug, Clone)]
pub(crate) struct AfterRun {
    /// The reference of the hook: the package of the row, the ordinal and the fingerprint of its payload.
    pub hook: HookRef,
    /// The collection of the change.
    pub collection: CollectionName,
    /// The operation of the change.
    pub operation: Operation,
    /// The sequence number of the commit.
    pub seq: u64,
    /// The id of the user of the commit, for the span; `None` when no user caused it.
    pub user_id: Option<String>,
    /// The context of the hook as the commit stored it: `record`, `old` (an update only), `user`, `authority`,
    /// `origin` and `seq` (spec 9.4), and the `texts` of the `json` values of the rows, which `runCall` of
    /// `server_module.js` puts back in the rows.
    context: Map<String, Value>,
    /// The origin of the run's writes: the commit's, one level deeper, with the collection of the change added to its
    /// chain, the mark of the commit, the source `Server`, and no caller (spec 9.2).
    pub origin: Origin,
}

/// True for a text of the authority that the runtime gives a hook (`lease::authority_text`).
fn known_authority(text: &str) -> bool {
    [HookAuthority::User, HookAuthority::Full]
        .into_iter()
        .filter_map(|authority| crate::lease::authority_text(authority).ok())
        .any(|known| known == text)
}

/// True for a text of the source that the runtime gives a hook (`lease::source_text`).
fn known_source(text: &str) -> bool {
    [WriteSource::Client, WriteSource::Server, WriteSource::Hook, WriteSource::Offboard]
        .into_iter()
        .filter_map(|source| crate::lease::source_text(source).ok())
        .any(|known| known == text)
}

/// True for a text of the kind of a session (`SessionKindValue::as_str`).
fn known_session_kind(text: &str) -> bool {
    [
        SessionKindValue::User,
        SessionKindValue::ApiToken,
        SessionKindValue::Impersonation,
        SessionKindValue::Package,
        SessionKindValue::Server,
    ]
    .into_iter()
    .any(|kind| kind.as_str() == text)
}

/// The operation of the text `text`; `None` for a text that no operation has.
fn operation_of(text: &str) -> Option<Operation> {
    [Operation::Create, Operation::Update, Operation::Delete].into_iter().find(|operation| operation.as_str() == text)
}

/// True for the stored `user` of a context: `null`, or an object of exactly `id` (a text), `role` (a text or `null`)
/// and `session` (exactly `kind`, a known text, `mfa`, a boolean, and `package` and `reason`, each a text or `null`):
/// the values of `lease::user_value`.
fn user_ok(user: &Value) -> bool {
    let Some(user) = user.as_object() else { return user.is_null() };
    let keys: std::collections::BTreeSet<&str> = user.keys().map(String::as_str).collect();
    let text_or_null = |value: Option<&Value>| value.is_some_and(|value| value.is_string() || value.is_null());
    let session_ok = user.get("session").and_then(Value::as_object).is_some_and(|session| {
        let keys: std::collections::BTreeSet<&str> = session.keys().map(String::as_str).collect();
        keys == ["kind", "mfa", "package", "reason"].into_iter().collect()
            && session.get("kind").and_then(Value::as_str).is_some_and(known_session_kind)
            && session.get("mfa").is_some_and(Value::is_boolean)
            && text_or_null(session.get("package"))
            && text_or_null(session.get("reason"))
    });
    keys == ["id", "role", "session"].into_iter().collect()
        && user.get("id").is_some_and(Value::is_string)
        && user.get("role").is_some_and(|role| role.is_string() || role.is_null())
        && session_ok
}

/// The number of the `texts` of a stored payload: 0 with no `texts`; `None` when it is not a list of JSON texts. The
/// check of a text builds no value.
fn text_count(texts: Option<&Value>) -> Option<usize> {
    let Some(texts) = texts else { return Some(0) };
    let texts = texts.as_array()?;
    let is_json = |text: &Value| text.as_str().is_some_and(|text| serde_json::from_str::<IgnoredAny>(text).is_ok());
    texts.iter().all(is_json).then_some(texts.len())
}

/// True for a row of a stored payload (`ferrobase_data::hook_input`): an object whose values are scalars, or `{"t":i}`
/// with `i` one of the `texts` texts.
fn row_ok(row: &Value, texts: usize) -> bool {
    let marker_ok = |marker: &Map<String, Value>| {
        marker.len() == 1 && marker.get("t").and_then(Value::as_u64).and_then(|t| usize::try_from(t).ok()).is_some_and(|t| t < texts)
    };
    row.as_object().is_some_and(|row| {
        row.values().all(|value| match value {
            Value::Object(marker) => marker_ok(marker),
            Value::Array(_) => false,
            _ => true,
        })
    })
}

/// The parts of the name `<collection>:<operation>:<ordinal>` of an `after` row.
fn name_parts(name: &str) -> Result<(CollectionName, Operation, u32), String> {
    let mut parts = name.rsplitn(3, ':');
    let (ordinal, operation, collection) = (parts.next(), parts.next(), parts.next());
    let ordinal = ordinal.and_then(|text| text.parse().ok()).ok_or("the name of the row has no ordinal")?;
    let operation = operation.and_then(operation_of).ok_or("the name of the row has no known operation")?;
    let collection = collection.and_then(|text| CollectionName::parse(text).ok()).ok_or("the name of the row has no collection")?;
    Ok((collection, operation, ordinal))
}

impl AfterRun {
    /// The run of the claimed row `job`: its name `<collection>:<operation>:<ordinal>`, its package and its payload,
    /// checked.
    ///
    /// # Errors
    ///
    /// The text of the first fault: a payload that is not a JSON object, a name, a package, an authority, a source, a
    /// user, a chain or a hook reference that the runner does not know.
    pub(crate) fn of_row(job: &ClaimedJob) -> Result<AfterRun, String> {
        let payload: Value = ferrobase_json::from_str(&job.payload).map_err(|error| format!("the stored payload is not JSON: {error}"))?;
        let Value::Object(mut payload) = payload else { return Err("the stored payload is not a JSON object".to_string()) };
        let (collection, operation, ordinal) = name_parts(&job.name)?;
        let package = PackageName::parse(&job.package).map_err(|_| "the package of the row is not a package name".to_string())?;
        let hook = payload.remove("hook").ok_or("the payload has no hook")?;
        let fingerprint = hook.get("fingerprint").and_then(Value::as_str).ok_or("the hook of the payload has no fingerprint")?;
        if hook.get("ordinal").and_then(Value::as_u64) != Some(u64::from(ordinal)) {
            return Err("the ordinal of the hook of the payload is not the ordinal of the name".to_string());
        }
        let hook = HookRef { package, ordinal, fingerprint: fingerprint.to_string() };
        if !payload.get("authority").and_then(Value::as_str).is_some_and(known_authority) {
            return Err("the payload has no known authority".to_string());
        }
        if !payload.get("origin").and_then(Value::as_str).is_some_and(known_source) {
            return Err("the payload has no known origin".to_string());
        }
        let user = payload.get("user").ok_or("the payload has no user")?;
        if !user_ok(user) {
            return Err("the user of the payload is not a user that the runtime gives".to_string());
        }
        let user_id = user.get("id").and_then(Value::as_str).map(str::to_string);
        let seq = payload.get("seq").and_then(Value::as_u64).ok_or("the payload has no sequence number")?;
        let texts = text_count(payload.get("texts")).ok_or("the texts of the payload are not a list of JSON texts")?;
        if !payload.get("record").is_some_and(|record| row_ok(record, texts)) {
            return Err("the payload has no record".to_string());
        }
        let old = payload.get("old");
        if (operation == Operation::Update) != old.is_some() || old.is_some_and(|old| !old.is_null() && !row_ok(old, texts)) {
            return Err("the old row of the payload does not fit its operation".to_string());
        }
        let depth = payload.remove("depth").and_then(|depth| depth.as_u64()).and_then(|depth| u8::try_from(depth).ok());
        let depth = depth.ok_or("the payload has no depth")?;
        let mut chain = match payload.remove("chain") {
            Some(Value::Array(chain)) => chain
                .iter()
                .map(|name| name.as_str().and_then(|name| CollectionName::parse(name).ok()))
                .collect::<Option<Vec<_>>>()
                .ok_or("the chain of the payload has a name that is not a collection")?,
            _ => return Err("the payload has no chain".to_string()),
        };
        let Some(Value::String(request_id)) = payload.remove("request_id") else {
            return Err("the payload has no request id".to_string());
        };
        // Only the keys of the context of an `after` run go to the hook (C7 of g88).
        let context: Map<String, Value> = payload
            .into_iter()
            .filter(|(key, _)| matches!(key.as_str(), "record" | "old" | "texts" | "user" | "authority" | "origin" | "seq"))
            .collect();
        chain.push(collection.clone());
        // No caller and the default kind: an `after` run acts for no user (its code may name one with `db.withActor`).
        // The source `Server`: the run is a new transaction of server code, though its depth is greater than 0. The
        // run's writes carry the impersonation mark of the commit (ruling 3 of the merge of 3a into 1c).
        let origin = Origin {
            depth: depth.saturating_add(1),
            chain,
            mark: job.mark.clone(),
            source: WriteSource::Server,
            ..Origin::new(request_id, None)
        };
        Ok(AfterRun { hook, collection, operation, seq, user_id, context, origin })
    }

    /// The context of the attempt `attempt` (1 for the first run) of the run of the row `id` as JSON text: the stored
    /// context and `run: { id, attempt, committedAt }` (ruling 7 of g88, G145); the engine adds `db`. `created_at_ms`
    /// is the time of the row, which is the time of its commit: `committedAt`. The field [`IDS_FIELD`] holds the ULID
    /// that the run makes its ids from (`after_run_ulid`), and the engine removes the field before the hook runs.
    pub(crate) fn input_text(&self, id: &str, attempt: u32, created_at_ms: i64) -> String {
        let mut context = self.context.clone();
        context.insert("run".to_string(), json!({ "id": id, "attempt": attempt, "committedAt": created_at_ms }));
        context.insert(IDS_FIELD.to_string(), json!(ferrobase_data::after_run_ulid(id, created_at_ms)));
        Value::Object(context).to_string()
    }
}

/// The text of a failure for the log: the message of a thrown value (its stack is the field `stack`), the reason of a
/// failed load. The text is not escaped here: the text formatter of the log escapes each field.
pub(crate) fn detail(error: &CallError) -> String {
    match error {
        CallError::Thrown { message, .. } => message.clone(),
        CallError::NeverEnds => "the call awaits a promise that nothing resolves".to_string(),
        CallError::LoadFailed(reason) => format!("the load of the runtime failed: {reason}"),
        CallError::UnknownJob(name) => format!("no job is defined with the name {name}"),
        CallError::UnknownRegistryEntry { registry, index } => {
            format!("the table of the generation has no function entry {index} of the registry {registry}")
        }
        CallError::Floating => "the call ended with work in flight: a request that it did not await".to_string(),
        CallError::Timeout(_) | CallError::OutOfMemory | CallError::Recreated(_) | CallError::Abandoned => String::new(),
    }
}

/// The mapped stack of a thrown value; empty for each other failure.
pub(crate) fn stack_of(error: &CallError) -> &str {
    match error {
        CallError::Thrown { stack, .. } => stack,
        _ => "",
    }
}

/// The span of an `after` run (spec 12.2, item 2): `debug`, with the request id of the write and the sequence number
/// of its commit, the id and the attempt of the row; the build id of the place and `pool`, the key of its pool, as the
/// span of a job has it (plan 9-1, Task 10); `duration_us`, `outcome` and `reason` are recorded at its end.
pub(crate) fn span_of(run: &AfterRun, job: &ClaimedJob, build_id: &str, pool: Option<crate::PoolKey>) -> tracing::Span {
    tracing::debug_span!(
        "ferrobase.after",
        package = run.hook.package.as_str(),
        kind = "after",
        collection = %run.collection,
        operation = run.operation.as_str(),
        run.id = job.id.as_str(),
        attempt = job.attempts,
        request_id = run.origin.request_id.as_str(),
        user.id = run.user_id.as_deref(),
        seq = run.seq,
        depth = run.origin.depth,
        build_id,
        pool = pool.map(tracing::field::display),
        duration_us = tracing::field::Empty,
        outcome = tracing::field::Empty,
        reason = tracing::field::Empty,
    )
}

#[cfg(test)]
mod tests {
    use ferrobase_data::{HookAuthority, SessionKindValue, WriteSource, test_id, test_user};

    /// The texts of the writer (`ferrobase_data::after_rows`, pinned there too) are the texts that the runner checks:
    /// a change on one side fails here or there.
    #[test]
    fn the_texts_of_the_runner_are_the_texts_of_the_writer() {
        assert_eq!(crate::lease::authority_text(HookAuthority::User).unwrap(), "user");
        assert_eq!(crate::lease::authority_text(HookAuthority::Full).unwrap(), "full");
        assert_eq!(crate::lease::source_text(WriteSource::Client).unwrap(), "client");
        assert_eq!(crate::lease::source_text(WriteSource::Server).unwrap(), "server");
        assert_eq!(crate::lease::source_text(WriteSource::Hook).unwrap(), "hook");
        assert_eq!(crate::lease::source_text(WriteSource::Offboard).unwrap(), "offboard");
        for text in ["user", "full"] {
            assert!(super::known_authority(text), "{text}");
        }
        for text in ["client", "server", "hook"] {
            assert!(super::known_source(text), "{text}");
        }
        assert!(!super::known_authority("admin") && !super::known_source("cli"), "an unknown text is refused");
        let kinds = [
            SessionKindValue::User,
            SessionKindValue::ApiToken,
            SessionKindValue::Impersonation,
            SessionKindValue::Package,
            SessionKindValue::Server,
        ];
        for kind in kinds {
            assert!(super::known_session_kind(kind.as_str()), "{}", kind.as_str());
        }
        assert_eq!(kinds.map(SessionKindValue::as_str), ["user", "api_token", "impersonation", "package", "server"]);
        assert!(!super::known_session_kind("root"));
        let user = crate::lease::user_value(&test_user(test_id("alice"), "member"));
        let session = serde_json::json!({ "kind": "user", "mfa": false, "package": null, "reason": null });
        assert_eq!(user, serde_json::json!({ "id": test_id("alice"), "role": "member", "session": session }));
        assert!(super::user_ok(&user), "the user of the runtime passes the check of the runner");
        assert!(super::user_ok(&serde_json::Value::Null));
        let token = serde_json::json!({ "id": "u", "role": "member", "session": session, "token": "t" });
        assert!(!super::user_ok(&token), "a user with another key is refused");
    }

    /// Merge item M1: a user of a package session (kind `package`, with its package and reason) passes the check of the
    /// runner, and a session with a missing key, another key or a value of the wrong type is refused.
    #[test]
    fn the_user_of_a_package_session_passes_and_a_wrong_session_fails_closed() {
        let mut alice = test_user(test_id("alice"), "member");
        alice.session = ferrobase_data::SessionValues {
            kind: SessionKindValue::Package,
            mfa: false,
            package: Some("demo".to_string()),
            reason: Some("share link".to_string()),
        };
        let user = crate::lease::user_value(&alice);
        let session = serde_json::json!({ "kind": "package", "mfa": false, "package": "demo", "reason": "share link" });
        assert_eq!(user, serde_json::json!({ "id": test_id("alice"), "role": "member", "session": session }));
        assert!(super::user_ok(&user));
        let with_session = |session: serde_json::Value| serde_json::json!({ "id": "u", "role": null, "session": session });
        let refused = [
            serde_json::json!({ "kind": "package", "mfa": false }),
            serde_json::json!({ "kind": "package", "mfa": false, "package": "demo" }),
            serde_json::json!({ "kind": "package", "mfa": false, "package": "demo", "reason": null, "token": "t" }),
            serde_json::json!({ "kind": "package", "mfa": false, "package": 1, "reason": null }),
            serde_json::json!({ "kind": "package", "mfa": false, "package": null, "reason": true }),
            serde_json::json!({ "kind": "root", "mfa": false, "package": null, "reason": null }),
        ];
        for session in refused {
            assert!(!super::user_ok(&with_session(session.clone())), "{session}");
        }
    }

    /// The rows of a stored payload hold scalars and markers of `texts` only, and each text is JSON: each other payload
    /// fails the row.
    #[test]
    fn a_row_or_a_text_that_the_writer_does_not_store_fails_closed() {
        let session = serde_json::json!({ "kind": "user", "mfa": false, "package": null, "reason": null });
        let run = |record: serde_json::Value, texts: Option<serde_json::Value>| {
            let mut payload = serde_json::json!({
                "record": record, "user": { "id": "u", "role": null, "session": session }, "authority": "user",
                "origin": "client", "seq": 1, "chain": [], "depth": 0, "request_id": "r",
                "hook": { "ordinal": 0, "fingerprint": "fp" },
            });
            if let Some(texts) = texts {
                payload["texts"] = texts;
            }
            super::AfterRun::of_row(&ferrobase_data::ClaimedJob {
                id: "id".to_string(),
                kind: ferrobase_data::JobKind::After,
                package: "notes".to_string(),
                name: "notes/notes:create:0".to_string(),
                payload: payload.to_string(),
                attempts: 1,
                origin: None,
                mark: None,
                created_at_ms: 0,
                key: None,
            })
        };
        let marked = || serde_json::json!({ "data": { "t": 0 }, "title": "a", "count": 1, "done": true, "memo": null });
        assert!(run(marked(), Some(serde_json::json!(["[1]"]))).is_ok());
        for (record, texts) in [
            (marked(), None),
            (marked(), Some(serde_json::json!([]))),
            (marked(), Some(serde_json::json!(["[1"]))),
            (marked(), Some(serde_json::json!([1]))),
            (marked(), Some(serde_json::json!("[1]"))),
            (serde_json::json!({ "data": [1] }), None),
            (serde_json::json!({ "data": { "a": 1 } }), None),
            (serde_json::json!({ "data": { "t": 0, "a": 1 } }), Some(serde_json::json!(["1"]))),
        ] {
            assert!(run(record.clone(), texts.clone()).is_err(), "{record} {texts:?}");
        }
    }

    /// The name of a row: a collection, a known operation and an ordinal; each other text fails closed.
    #[test]
    fn the_name_of_a_row_parses_or_fails_closed() {
        let (collection, operation, ordinal) = super::name_parts("notes/notes:update:2").unwrap();
        assert_eq!((collection.to_string(), operation.as_str(), ordinal), ("notes/notes".to_string(), "update", 2));
        for name in ["notes/notes:upsert:0", "notes/notes:create:x", "notes/notes:create", "Notes/notes:create:0", "notes/:create:0"] {
            assert!(super::name_parts(name).is_err(), "{name}");
        }
    }
}
