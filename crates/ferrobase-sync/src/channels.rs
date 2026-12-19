//! Channels (spec 9): lossy messages between the connections that subscribe to one channel and key. The hub reads the
//! channel definitions of the live generation through a [`ChannelService`]; the binary implements it over the live pool,
//! so this crate needs no JS runtime outside its test support.
//!
//! The [`ChannelTable`] of the hub holds, for each channel and key, a `Weak` link to the queue of each connection that
//! subscribes (plan ruling 16): a connection that ends with no `chunsub` leaves only a dead link, which the next walk of
//! the table removes.
use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
};

use ferrobase_data::{CheckOperation, CollectionName, CommitMark, User};

use crate::{
    auth::{Binding, Scopes},
    protocol::ErrorBody,
};

/// Who may subscribe or publish (spec 9.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelRule {
    /// Each connection with a user. Any key, or none.
    SignedIn,
    /// The key is a row id of `collection`: the user passes when the rule of `operation` passes on that row.
    Row {
        /// The collection of the row.
        collection: CollectionName,
        /// The operation whose rule decides.
        operation: RowCan,
    },
    /// Server code decides ([`ChannelService::decide`]).
    Function,
}

/// The operation of a row rule (spec 9.1 `can`). Only these two: the check of a create or a delete rule on a row that has
/// only its id could pass for any id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowCan {
    /// The read rule of the row.
    Read,
    /// The update rule of the row.
    Update,
}

impl RowCan {
    /// The operation of [`ferrobase_data::Database::check`] for this rule.
    #[must_use]
    pub fn check_operation(self) -> CheckOperation {
        match self {
            RowCan::Read => CheckOperation::Read,
            RowCan::Update => CheckOperation::Update,
        }
    }
}

/// One channel of the live generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelDef {
    /// The full name, such as `boards.cursors`.
    pub name: String,
    /// Who may subscribe.
    pub subscribe: ChannelRule,
    /// Who may publish; `None` when no client may.
    pub publish: Option<ChannelRule>,
    /// The largest `data` of a message in bytes; `None` for the hub's limit.
    pub max_bytes: Option<usize>,
    /// The client publishes of one subscription in each second; `None` for the hub's limit.
    pub publish_per_second: Option<u32>,
}

/// The use of a function rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleUse {
    /// The `subscribe` rule, at `chsub`.
    Subscribe,
    /// The `publish` rule, at the first `chpub` of a subscription.
    Publish,
}

/// One run of a function rule.
///
/// `Debug` leaves out `binding`: the log does not need the id of a session.
pub struct RuleRequest {
    /// The full name of the channel, with no key.
    pub channel: String,
    /// The key of the subscription; `None` when the `chsub` had no `:`.
    pub key: Option<String>,
    /// The rule that runs.
    pub rule: RuleUse,
    /// The user of the connection.
    pub user: User,
    /// The scopes of the connection's API token; `None` for a session.
    pub scopes: Option<Scopes>,
    /// The mark of the commits of an impersonation session; `None` for another session.
    pub mark: Option<CommitMark>,
    /// What the connection is bound to (the session or the API token of its `hello`), for the recheck of the user
    /// before a write of the rule's `db`.
    pub binding: Binding,
    /// The request id of the run, for the log.
    pub request_id: String,
}

impl std::fmt::Debug for RuleRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuleRequest")
            .field("channel", &self.channel)
            .field("key", &self.key)
            .field("rule", &self.rule)
            .field("user", &self.user.id)
            .field("scopes", &self.scopes)
            .field("mark", &self.mark)
            .field("request_id", &self.request_id)
            .finish_non_exhaustive()
    }
}

/// The future of one run of a function rule: `Ok(true)` lets the user pass; `Ok(false)` and an `Err` refuse.
pub type RuleFuture = Pin<Box<dyn Future<Output = Result<bool, ErrorBody>> + Send>>;

/// The bridge from the hub to the channel definitions of the server code. The binary implements it over the live pool.
pub trait ChannelService: Send + Sync {
    /// The channel `name` (with no key) of the current generation; `None` when no channel has the name.
    fn channel(&self, name: &str) -> Option<ChannelDef>;

    /// Runs the function rule of `request.channel` for `request.rule`.
    fn decide(&self, request: RuleRequest) -> RuleFuture;
}

/// The service of a hub with no server code: no channel exists.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoChannels;

impl ChannelService for NoChannels {
    fn channel(&self, _name: &str) -> Option<ChannelDef> {
        None
    }

    fn decide(&self, _request: RuleRequest) -> RuleFuture {
        Box::pin(async { Err(ErrorBody::new("unknown_channel", "this server has no channel of this name".into())) })
    }
}

/// The bounded queue of the channel messages of one connection (plan ruling 8). The table holds `Weak` links to it; the
/// connection holds the one `Arc`, so the queue ends with the connection.
#[derive(Debug, Default)]
pub(crate) struct ChannelQueue {}

/// A channel and its key: the entries of the table.
type ChannelKey = (String, Option<String>);

/// A subscription in the table: the id of its connection and the id of its `chsub`.
type Link = (u64, String);

/// The subscriptions of all connections by channel and key (a field of the hub, plan ruling 16).
#[derive(Debug, Default)]
pub(crate) struct ChannelTable {
    links: Mutex<HashMap<ChannelKey, HashMap<Link, Weak<ChannelQueue>>>>,
}

impl ChannelTable {
    fn links(&self) -> MutexGuard<'_, HashMap<ChannelKey, HashMap<Link, Weak<ChannelQueue>>>> {
        // The map has no invariant that a panic can break half way.
        self.links.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds the subscription `sub` of the connection `connection` to `channel` and `key`, with a link to `queue`. The
    /// drop of the returned entry removes it.
    pub(crate) fn insert(
        self: &Arc<Self>,
        channel: &str,
        key: Option<&str>,
        connection: u64,
        sub: &str,
        queue: &Arc<ChannelQueue>,
    ) -> TableEntry {
        let entry =
            TableEntry { table: self.clone(), key: (channel.to_string(), key.map(str::to_string)), link: (connection, sub.to_string()) };
        self.links().entry(entry.key.clone()).or_default().insert(entry.link.clone(), Arc::downgrade(queue));
        entry
    }

    fn remove(&self, key: &ChannelKey, link: &Link) {
        let mut links = self.links();
        if let Some(subs) = links.get_mut(key) {
            subs.remove(link);
            if subs.is_empty() {
                links.remove(key);
            }
        }
    }

    /// The queues of the live subscriptions of `channel` and `key`, each with its connection and its `chsub` id. A dead
    /// link (of a connection that ended with no removal) is removed here.
    pub(crate) fn queues(&self, channel: &str, key: Option<&str>) -> Vec<(u64, String, Arc<ChannelQueue>)> {
        let mut links = self.links();
        let table_key = (channel.to_string(), key.map(str::to_string));
        let Some(subs) = links.get_mut(&table_key) else { return Vec::new() };
        let mut live = Vec::new();
        subs.retain(|(connection, sub), queue| match queue.upgrade() {
            Some(queue) => {
                live.push((*connection, sub.clone(), queue));
                true
            }
            None => false,
        });
        if subs.is_empty() {
            links.remove(&table_key);
        }
        live
    }

    /// The links of `channel` and `key`, the dead ones too. A test reading.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn link_count(&self, channel: &str, key: Option<&str>) -> usize {
        self.links().get(&(channel.to_string(), key.map(str::to_string))).map_or(0, HashMap::len)
    }
}

/// One subscription in the [`ChannelTable`]; its drop removes it.
#[derive(Debug)]
#[must_use = "dropping the entry removes the subscription from the table"]
pub(crate) struct TableEntry {
    table: Arc<ChannelTable>,
    key: ChannelKey,
    link: Link,
}

impl Drop for TableEntry {
    fn drop(&mut self) {
        self.table.remove(&self.key, &self.link);
    }
}

/// A live channel subscription of a connection: its channel, its key and the definition that it was made with. The drop
/// removes it from the hub's table.
#[derive(Debug)]
pub struct ChannelSubscription {
    /// The full name of the channel, with no key.
    pub channel: String,
    /// The key; `None` when the `chsub` had no `:`.
    pub key: Option<String>,
    /// The definition of the channel at the `chsub`: its rules hold for the life of the subscription.
    pub def: ChannelDef,
    _entry: TableEntry,
}

impl ChannelSubscription {
    /// The subscription `sub` of `connection`, added to `table` with a link to `queue`.
    pub(crate) fn new(
        table: &Arc<ChannelTable>,
        connection: u64,
        sub: &str,
        def: ChannelDef,
        key: Option<String>,
        queue: &Arc<ChannelQueue>,
    ) -> ChannelSubscription {
        let entry = table.insert(&def.name, key.as_deref(), connection, sub, queue);
        ChannelSubscription { channel: def.name.clone(), key, def, _entry: entry }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{ChannelQueue, ChannelTable};

    /// Plan ruling 16: a link whose queue is gone (a connection that ended with no removal) is removed by the next walk
    /// of the table, and the later drop of its entry does no harm. The twin: a live link stays.
    #[test]
    fn a_dead_link_is_removed_by_the_next_walk() {
        let table = Arc::new(ChannelTable::default());
        let live = Arc::new(ChannelQueue::default());
        let dead = Arc::new(ChannelQueue::default());
        let _live_entry = table.insert("notes.feed", Some("k"), 1, "h1", &live);
        let dead_entry = table.insert("notes.feed", Some("k"), 2, "h1", &dead);
        assert_eq!(table.link_count("notes.feed", Some("k")), 2);
        drop(dead);
        let queues = table.queues("notes.feed", Some("k"));
        assert_eq!(queues.iter().map(|(connection, sub, _)| (*connection, sub.as_str())).collect::<Vec<_>>(), vec![(1, "h1")]);
        assert_eq!(table.link_count("notes.feed", Some("k")), 1);
        drop(dead_entry);
        assert_eq!(table.link_count("notes.feed", Some("k")), 1);
        assert_eq!(table.link_count("notes.feed", None), 0, "a key is its own entry");
    }

    /// The drop of the last entry of a channel and key removes the entry of the map.
    #[test]
    fn the_drop_of_an_entry_removes_its_link() {
        let table = Arc::new(ChannelTable::default());
        let queue = Arc::new(ChannelQueue::default());
        let entry = table.insert("notes.feed", None, 1, "h1", &queue);
        assert_eq!(table.link_count("notes.feed", None), 1);
        drop(entry);
        assert_eq!(table.link_count("notes.feed", None), 0);
        assert!(table.links().is_empty());
    }
}
