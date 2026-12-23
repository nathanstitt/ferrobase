//! A write with `before` hooks and no JS: one closure is the `before` hook of each create and update of the given
//! collections. It takes the record to store and gives the record to store back, or an error.
use std::time::Duration;

use ferrobase_data::{
    Authority, CollectionName, Database, HookCall, HookDeadline, HookError, HookInput, HookOutcome, HookReply, HookSession, HookTable, Op,
    Operation, Origin, Row, TxServer, User, WriteError,
};

/// The hook: the record in, the record to store out.
pub type Hook = Box<dyn FnMut(Row) -> Result<Row, HookError> + Send>;

struct BeforeHook {
    table: HookTable,
    hook: Hook,
}

impl HookSession for BeforeHook {
    fn table(&self) -> &HookTable {
        &self.table
    }

    fn call(&mut self, call: HookCall, _tx: &mut dyn TxServer, _deadline: HookDeadline) -> HookOutcome {
        let reply = match call.input {
            HookInput::Before { record, .. } => (self.hook)(record).map(HookReply::Record),
            _ => Ok(HookReply::Done),
        };
        HookOutcome { reply, cpu: Duration::ZERO }
    }
}

/// A session whose `before` hook of each create and update of `collections` is `hook`.
pub fn session(collections: &[CollectionName], hook: Hook) -> Box<dyn HookSession> {
    let keys: Vec<(CollectionName, Operation)> = collections
        .iter()
        .flat_map(|collection| [Operation::Create, Operation::Update].map(|operation| (collection.clone(), operation)))
        .collect();
    session_of(&keys, hook)
}

/// A session whose `before` hook of each (collection, operation) of `keys` is `hook`.
pub fn session_of(keys: &[(CollectionName, Operation)], hook: Hook) -> Box<dyn HookSession> {
    let mut table = HookTable::default();
    for key in keys {
        table.before.insert(key.clone(), vec![0]);
    }
    Box::new(BeforeHook { table, hook })
}

/// The write of `ops` as `user` with the session of [`session`], under `key` when one is given. Returns the number of
/// the commit.
///
/// # Errors
///
/// The error of the write.
pub fn write(
    db: &Database,
    user: &User,
    key: Option<&ferrobase_data::WriteKey>,
    collections: &[CollectionName],
    ops: Vec<Op>,
    hook: Hook,
) -> Result<u64, WriteError> {
    write_with(db, user, key, ops, session(collections, hook))
}

/// The write of `ops` as `user` with `session`, under `key` when one is given. Returns the number of the commit.
///
/// # Errors
///
/// The error of the write.
pub fn write_with(
    db: &Database,
    user: &User,
    key: Option<&ferrobase_data::WriteKey>,
    ops: Vec<Op>,
    session: Box<dyn HookSession>,
) -> Result<u64, WriteError> {
    let origin = Origin { request_id: String::new(), caller: Some(user.clone()), depth: 0, chain: Vec::new(), mark: None };
    db.write_keyed_with(&Authority::User(user.clone()), origin, key, ops, Some(session)).map(|written| written.seq)
}

/// A rejection of an app, with no field.
#[must_use]
pub fn rejected(message: &str) -> HookError {
    HookError::Rejected { reason: "rejected_by_test".to_string(), message: message.to_string(), field: None }
}
