//! The rows of the `after` runs of a commit (rulings 4, 5 and 6 of g88): the commit of a record write stores one row of
//! `_jobs` (kind `after`) for each run, in its own transaction, so that a run is never lost. The pool publishes the
//! `after` hooks of its current generation as an [`AfterSet`] (`Database::set_after_hooks`); the writer reads only
//! that set and never calls into the pool.
use std::collections::BTreeMap;

use serde_json::{Map, Value as Json, json};

use crate::capture::{HookedChange, hooked_changes};
use crate::database::{CommitTools, Feed, WriteError, write_storage};
use crate::jobs::{AfterRow, insert_after_on, new_after_id};
use crate::names::{CollectionName, PackageName};
use crate::session::{HookAuthority, Operation, Origin, RecordChange, WriteSource};

/// The reference of one `after` hook (ruling 2 of g88): its package, its place among the `after` hooks of that package
/// for its collection and operation (in registration order), and the fingerprint of the hook. A run finds its hook
/// again with these values; the writer only stores them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookRef {
    /// The package of the hook.
    pub package: PackageName,
    /// The place of the hook among the `after` hooks of its package for the same collection and operation, from 0.
    pub ordinal: u32,
    /// The fingerprint of the hook (ruling 2 of g88), as the pool gives it.
    pub fingerprint: String,
}

/// The `after` hooks of one generation of server code, for each collection and operation, in registration order. The
/// commit of a record write writes one row for each change of a pair of the set and each hook of that pair.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AfterSet {
    hooks: BTreeMap<(CollectionName, Operation), Vec<HookRef>>,
}

impl AfterSet {
    /// The set of the hooks `hooks`. A pair with no hook is the same as no pair.
    #[must_use]
    pub fn new(hooks: BTreeMap<(CollectionName, Operation), Vec<HookRef>>) -> AfterSet {
        AfterSet { hooks: hooks.into_iter().filter(|(_, refs)| !refs.is_empty()).collect() }
    }

    /// True when the set has no hook: a commit writes no row.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.hooks.is_empty()
    }

    /// The hooks of `collection` and `operation`, in registration order; empty when it has none.
    fn hooks_of(&self, collection: &CollectionName, operation: Operation) -> &[HookRef] {
        // The key is built for the lookup only: a clone of a name is cheap beside the insert of a row.
        self.hooks.get(&(collection.clone(), operation)).map_or(&[], Vec::as_slice)
    }

    /// True when a hook of the set is on `collection`, for any operation.
    fn has_collection(&self, collection: &CollectionName) -> bool {
        self.hooks.keys().any(|(name, _)| name == collection)
    }
}

/// The `authority` text of the context of an `after` run: the same text as `lease::authority_text` of the JS runtime
/// (`user` or `full`). The runner checks the text again and fails closed on a text that it does not know.
pub(crate) fn authority_text(authority: HookAuthority) -> &'static str {
    match authority {
        HookAuthority::User => "user",
        HookAuthority::Full => "full",
    }
}

/// The `origin` text of the context of an `after` run: the same text as `lease::source_text` of the JS runtime
/// (`client`, `server`, `hook` or `offboard`). The runner checks the text again and fails closed on a text that it does
/// not know.
pub(crate) fn source_text(source: WriteSource) -> &'static str {
    match source {
        WriteSource::Client => "client",
        WriteSource::Server => "server",
        WriteSource::Hook => "hook",
        WriteSource::Offboard => "offboard",
    }
}

/// The user of the context of an `after` run: the same values as `lease::user_value` of the JS runtime (the id, the
/// role, and the kind, `mfa`, `package` and `reason` of the session). Never a credential, a token or a secret of the
/// session.
fn user_value(user: &crate::scalar::User) -> Json {
    let session = &user.session;
    json!({
        "id": user.id.as_str(),
        "role": user.role,
        "session": { "kind": session.kind.as_str(), "mfa": session.mfa, "package": session.package, "reason": session.reason },
    })
}

/// The part of the context that is the same for each hook of one change: `record`, `old` (for an update only),
/// `user`, `authority`, `origin`, `seq`, `chain`, `depth` and `request_id`. `chain` and `depth` are those of the commit:
/// the writes of the run are one level deeper, with the collection of the change added to the chain.
fn change_context(
    change: &RecordChange,
    origin: &Origin,
    authority: HookAuthority,
    seq: u64,
) -> Result<Map<String, Json>, serde_json::Error> {
    let mut context = Map::new();
    // The record of a delete is its last row, as the listener of the JS runtime gives it.
    let record = change.record.as_ref().or(change.old.as_ref());
    context.insert("record".to_string(), serde_json::to_value(record)?);
    if change.operation == Operation::Update {
        context.insert("old".to_string(), serde_json::to_value(change.old.as_ref())?);
    }
    context.insert("user".to_string(), origin.caller.as_ref().map_or(Json::Null, user_value));
    context.insert("authority".to_string(), Json::String(authority_text(authority).to_string()));
    context.insert("origin".to_string(), Json::String(source_text(origin.source).to_string()));
    context.insert("seq".to_string(), json!(seq));
    context.insert("chain".to_string(), Json::Array(origin.chain.iter().map(|name| Json::String(name.to_string())).collect()));
    context.insert("depth".to_string(), json!(origin.depth));
    context.insert("request_id".to_string(), Json::String(origin.request_id.clone()));
    Ok(context)
}

/// The chain of the runs of a commit for the log: the chain of the commit and the collection of the first run.
fn chain_text(origin: &Origin, collection: &CollectionName) -> String {
    origin.chain.iter().chain(std::iter::once(collection)).map(ToString::to_string).collect::<Vec<_>>().join(" > ")
}

/// Logs a change whose row cannot be read for its `after` hooks: its hooks do not run, and the commit stays. The log
/// has no value of the row.
fn log_skipped(collection: &CollectionName, operation: Operation, origin: &Origin, seq: i64) {
    tracing::error!(
        collection = %collection,
        operation = operation.as_str(),
        seq,
        request_id = %origin.request_id,
        "after_hook_skipped: the record of a change cannot be read (it does not convert, or the schema does not know its collection); its after hooks do not run"
    );
}

/// One run before its row: the collection and the operation of its change, its context, and its hook.
struct Run<'a> {
    collection: &'a CollectionName,
    operation: Operation,
    context: &'a Map<String, Json>,
    hook: &'a HookRef,
}

/// Writes the rows of the `after` runs of the commit `seq` at the time `at` in the open transaction `tx`: one row for
/// each change that a record write made (`by_record`) of a pair of `feed.after` and each hook of that pair, in the
/// order of the changes and then of the hooks. Call it after the stamp, so that each record has its last `_version`.
/// Returns the number of rows; more than 0 wakes the after runner after the commit.
///
/// An old row that cannot be read gives only its id, as the listener of the JS runtime gives it: the `record` of a
/// delete and the `old` of an update are `{ "id" }`. A change whose new row cannot be read, or whose collection the
/// schema or the columns do not know, writes no row: `after_hook_skipped` is logged and the commit stays. A commit at
/// or above the hook depth limit (`CommitTools::depth_limit`) writes no row and logs `after_hook_depth`.
///
/// # Errors
///
/// `row_too_large` when the row of a run is above the store limit; `storage` when an insert fails for another cause, or
/// when the sequence number or the index of a run is out of range: the commit fails.
pub(crate) fn write_rows(
    tx: &rusqlite::Transaction<'_>,
    feed: &Feed<'_>,
    origin: &Origin,
    authority: HookAuthority,
    commit: CommitTools<'_>,
    seq: i64,
    at: i64,
) -> Result<usize, WriteError> {
    if feed.after.is_empty() {
        return Ok(0);
    }
    let number = u64::try_from(seq).map_err(|e| write_storage(format!("the sequence number {seq} is out of range: {e}")))?;
    let mut contexts = Vec::new();
    for hooked in hooked_changes(feed, commit.schema, |collection| feed.after.has_collection(collection)) {
        match hooked {
            HookedChange::Read { collection, change } => {
                if feed.after.hooks_of(&collection, change.operation).is_empty() {
                    continue;
                }
                match change_context(&change, origin, authority, number) {
                    Ok(context) => contexts.push((collection, change.operation, context)),
                    Err(_) => log_skipped(&collection, change.operation, origin, seq),
                }
            }
            HookedChange::Unreadable { collection, operation } => {
                if !feed.after.hooks_of(&collection, operation).is_empty() {
                    log_skipped(&collection, operation, origin, seq);
                }
            }
        }
    }
    let runs: Vec<Run<'_>> = contexts
        .iter()
        .flat_map(|(collection, operation, context)| {
            feed.after.hooks_of(collection, *operation).iter().map(move |hook| Run { collection, operation: *operation, context, hook })
        })
        .collect();
    let Some(first) = runs.first() else { return Ok(0) };
    if origin.depth >= commit.depth_limit {
        tracing::error!(
            collection = %first.collection,
            operation = first.operation.as_str(),
            seq,
            request_id = %origin.request_id,
            depth = origin.depth,
            limit = commit.depth_limit,
            chain = %chain_text(origin, first.collection),
            runs = runs.len(),
            "after_hook_depth: a commit at the hook depth limit fires no after hook"
        );
        return Ok(0);
    }
    for (index, run) in runs.iter().enumerate() {
        let index = u32::try_from(index).map_err(|e| write_storage(format!("the commit {seq} has too many after runs: {e}")))?;
        let mut payload = run.context.clone();
        payload.insert("hook".to_string(), json!({ "ordinal": run.hook.ordinal, "fingerprint": run.hook.fingerprint }));
        let payload = serde_json::to_string(&Json::Object(payload))
            .map_err(|e| write_storage(format!("the context of an after run does not convert to JSON: {e}")))?;
        let row = AfterRow {
            package: run.hook.package.as_str().to_string(),
            name: format!("{}:{}:{}", run.collection, run.operation.as_str(), run.hook.ordinal),
            payload,
        };
        let id = new_after_id(number, index, commit.seed, commit.next_id);
        // The row holds `record` and `old`, so it can pass the store limit when the record itself does not.
        insert_after_on(tx, &row, origin, at, &id).map_err(|error| match error.sqlite_error_code() {
            Some(rusqlite::ErrorCode::TooBig) => WriteError::RowTooLarge { collection: run.collection.clone(), field: None },
            _ => WriteError::Storage(format!("an after run could not be stored: {error}")),
        })?;
    }
    Ok(runs.len())
}

#[cfg(test)]
mod tests {
    use super::{authority_text, source_text};
    use crate::session::{HookAuthority, WriteSource};

    /// The texts are those of `lease::authority_text` and `lease::source_text` of the JS runtime, which checks them
    /// again when it runs the row: a change here must change both.
    #[test]
    fn the_texts_of_the_context_are_the_texts_of_the_js_runtime() {
        assert_eq!(authority_text(HookAuthority::User), "user");
        assert_eq!(authority_text(HookAuthority::Full), "full");
        assert_eq!(source_text(WriteSource::Client), "client");
        assert_eq!(source_text(WriteSource::Server), "server");
        assert_eq!(source_text(WriteSource::Hook), "hook");
        assert_eq!(source_text(WriteSource::Offboard), "offboard");
    }

    /// The stored user has the values of `lease::user_value` of the JS runtime (merge item M1), which the runner checks
    /// again: exactly `id`, `role` and `session` (`kind`, `mfa`, `package`, `reason`). A user of a package session keeps
    /// its package and its reason.
    #[test]
    fn the_stored_user_has_the_values_of_the_js_runtime() {
        use crate::scalar::{SessionKindValue, SessionValues, test_user};
        let user = super::user_value(&test_user("alice", "member"));
        let session = serde_json::json!({ "kind": "user", "mfa": false, "package": null, "reason": null });
        assert_eq!(user, serde_json::json!({ "id": "alice", "role": "member", "session": session }));
        let mut packaged = test_user("bob", "member");
        packaged.session = SessionValues {
            kind: SessionKindValue::Package,
            mfa: false,
            package: Some("demo".to_string()),
            reason: Some("share link".to_string()),
        };
        let session = serde_json::json!({ "kind": "package", "mfa": false, "package": "demo", "reason": "share link" });
        assert_eq!(super::user_value(&packaged), serde_json::json!({ "id": "bob", "role": "member", "session": session }));
    }
}
