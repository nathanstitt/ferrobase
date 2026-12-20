//! Channels (spec 9): lossy messages between the connections that subscribe to one channel and key. The hub reads the
//! channel definitions of the live generation through a [`ChannelService`]; the binary implements it over the live pool,
//! so this crate needs no JS runtime outside its test support.
//!
//! The [`ChannelTable`] of the hub holds, for each channel and key, a `Weak` link to the queue of each connection that
//! subscribes (plan ruling 16): a connection that ends with no `chunsub` leaves only a dead link, which the next walk of
//! the table removes.
//!
//! Each connection has one bounded [`ChannelQueue`] for the messages of all its channel subscriptions (plan ruling 8). A
//! full queue drops its oldest message and counts it for that message's subscription; the next `chmsg` of a subscription
//! with a count comes after one `chgap`.
use std::{
    collections::{HashMap, VecDeque},
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
    time::Duration,
};

use ferrobase_data::{CheckOperation, CollectionName, CommitMark, User};
use tokio::sync::Notify;

use crate::{
    auth::{Binding, Scopes},
    limits::TokenBucket,
    protocol::{ErrorBody, ServerMessage},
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
    Function {
        /// The identity of the code of the rule: the build id of the JS generation that defines it (plan 2d-2, ruling AI).
        /// A code swap that changes the build changes the definition, so `Hub::recheck_channel_defs` ends the
        /// subscriptions of the old code. Empty for a Rust rule: the stop of its package ends its subscriptions.
        build: String,
    },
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

/// One published message, shared by the queues of all its subscriptions.
#[derive(Debug)]
pub(crate) struct Published {
    /// The message, shared by the `chmsg` frames of all its recipients (no copy for each recipient).
    pub(crate) data: Arc<serde_json::Value>,
    /// The id of the user who published it; `None` for server code.
    pub(crate) from: Option<String>,
    /// The hub's clock when it took the message, in milliseconds since the Unix epoch.
    pub(crate) at: i64,
}

/// One message in a queue: the `chsub` id and the serial of the subscription that gets it.
#[derive(Debug)]
struct Queued {
    id: String,
    serial: u64,
    message: Arc<Published>,
}

/// What a [`ChannelQueue`] holds.
#[derive(Debug, Default)]
struct QueueState {
    /// The messages, the oldest first.
    messages: VecDeque<Queued>,
    /// The dropped messages of each subscription since its last `chmsg`, by serial, with its `chsub` id.
    dropped: HashMap<u64, (String, u64)>,
}

/// The bounded queue of the channel messages of one connection (plan ruling 8). The table holds `Weak` links to it; the
/// connection holds the one `Arc`, so the queue ends with the connection.
#[derive(Debug)]
pub(crate) struct ChannelQueue {
    /// The most messages that the queue holds (at least 1).
    capacity: usize,
    state: Mutex<QueueState>,
    /// Woken at each push; the connection's task waits on it.
    ready: Notify,
}

impl ChannelQueue {
    /// An empty queue of at most `capacity` messages (at least 1).
    pub(crate) fn new(capacity: usize) -> ChannelQueue {
        ChannelQueue { capacity: capacity.max(1), state: Mutex::default(), ready: Notify::new() }
    }

    fn state(&self) -> MutexGuard<'_, QueueState> {
        // A push and a drain change the state in steps that a panic cannot break half way.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds `message` for the subscription `id` with the serial `serial`. A full queue drops its oldest message first and
    /// counts it for that message's subscription.
    pub(crate) fn push(&self, id: &str, serial: u64, message: Arc<Published>) {
        {
            let mut state = self.state();
            while state.messages.len() >= self.capacity {
                let Some(oldest) = state.messages.pop_front() else { break };
                state.dropped.entry(oldest.serial).or_insert_with(|| (oldest.id, 0)).1 += 1;
            }
            state.messages.push_back(Queued { id: id.to_string(), serial, message });
        }
        self.ready.notify_one();
    }

    /// Ends when a push came since the last wait (a push before the wait counts).
    pub(crate) async fn ready(&self) {
        self.ready.notified().await;
    }

    /// Takes all messages as frames, in order. A message of a subscription for which `live(id, serial)` is false (one that
    /// ended in between) is dropped with its count. Before the first `chmsg` of a subscription with a count comes one
    /// `chgap`, and the count goes to 0.
    ///
    /// The lock is held only to take the messages and the counts out, and to put back the counts of live subscriptions that
    /// had no message in this drain; the frames are made with no lock, so a publisher never waits for them.
    pub(crate) fn drain(&self, live: impl Fn(&str, u64) -> bool) -> Vec<ServerMessage> {
        let (messages, mut dropped) = {
            let mut state = self.state();
            (std::mem::take(&mut state.messages), std::mem::take(&mut state.dropped))
        };
        let mut frames = Vec::with_capacity(messages.len());
        for Queued { id, serial, message } in messages {
            if !live(&id, serial) {
                continue;
            }
            if let Some((_, count)) = dropped.remove(&serial) {
                frames.push(ServerMessage::ChGap { id: id.clone(), dropped: count });
            }
            frames.push(ServerMessage::ChMsg { id, data: message.data.clone(), from: message.from.clone(), at: message.at });
        }
        dropped.retain(|serial, (id, _)| live(id, *serial));
        if !dropped.is_empty() {
            // A push since the take can have counted new drops of the same subscription: the counts add up.
            let mut state = self.state();
            for (serial, (id, count)) in dropped {
                state.dropped.entry(serial).or_insert_with(|| (id, 0)).1 += count;
            }
        }
        frames
    }
}

/// A channel and its key: the entries of the table.
type ChannelKey = (String, Option<String>);

/// A subscription in the table: the id of its connection and the id of its `chsub`.
type Link = (u64, String);

/// The value of a link: the serial of the subscription (unique in its connection) and its connection's queue.
type Target = (u64, Weak<ChannelQueue>);

/// The subscriptions of all connections by channel and key (a field of the hub, plan ruling 16).
#[derive(Debug, Default)]
pub(crate) struct ChannelTable {
    links: Mutex<HashMap<ChannelKey, HashMap<Link, Target>>>,
}

/// A live subscription that a walk of the table found: its connection, its `chsub` id, its serial and its queue.
pub(crate) struct LiveLink {
    pub(crate) connection: u64,
    pub(crate) sub: String,
    pub(crate) serial: u64,
    pub(crate) queue: Arc<ChannelQueue>,
}

impl ChannelTable {
    fn links(&self) -> MutexGuard<'_, HashMap<ChannelKey, HashMap<Link, Target>>> {
        // The map has no invariant that a panic can break half way.
        self.links.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds the subscription `sub` (with the serial `serial`) of the connection `connection` to `channel` and `key`, with a
    /// link to `queue`. The drop of the returned entry removes it.
    pub(crate) fn insert(
        self: &Arc<Self>,
        channel: &str,
        key: Option<&str>,
        (connection, sub, serial): (u64, &str, u64),
        queue: &Arc<ChannelQueue>,
    ) -> TableEntry {
        let entry =
            TableEntry { table: self.clone(), key: (channel.to_string(), key.map(str::to_string)), link: (connection, sub.to_string()) };
        self.links().entry(entry.key.clone()).or_default().insert(entry.link.clone(), (serial, Arc::downgrade(queue)));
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

    /// The live subscriptions of `channel` and `key`, each with its queue. A dead link (of a connection that ended with no
    /// removal) is removed here.
    pub(crate) fn queues(&self, channel: &str, key: Option<&str>) -> Vec<LiveLink> {
        let mut links = self.links();
        let table_key = (channel.to_string(), key.map(str::to_string));
        let Some(subs) = links.get_mut(&table_key) else { return Vec::new() };
        let mut live = Vec::new();
        subs.retain(|(connection, sub), (serial, queue)| match queue.upgrade() {
            Some(queue) => {
                live.push(LiveLink { connection: *connection, sub: sub.clone(), serial: *serial, queue });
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

/// The run of a function rule of a connection; its drop cancels the run (a run that ended is not touched).
#[derive(Debug)]
pub(crate) struct RuleRun {
    /// The number of the run: a decision is for the state of its number only.
    pub(crate) run: u64,
    abort: tokio::task::AbortHandle,
}

impl RuleRun {
    /// The run `run`, cancelled by `abort`.
    pub(crate) fn new(run: u64, abort: tokio::task::AbortHandle) -> RuleRun {
        RuleRun { run, abort }
    }
}

impl Drop for RuleRun {
    fn drop(&mut self) {
        self.abort.abort();
    }
}

/// Where the `publish` function rule of a subscription is (plan ruling 13). Only a function rule uses it: the other rules
/// decide at each `chpub`.
#[derive(Debug)]
pub(crate) enum PublishState {
    /// No `chpub` yet.
    Unchecked,
    /// The rule runs; the `data` of each `chpub` since the first waits here, in order.
    Deciding(RuleRun, VecDeque<serde_json::Value>),
    /// The rule passed: it holds for the life of the subscription.
    Allowed,
    /// The rule refused: it holds for the life of the subscription.
    Refused,
}

/// A live channel subscription of a connection: its channel, its key, the definition that it was made with, its publish
/// bucket and the state of its `publish` rule. The drop removes it from the hub's table and cancels a run of its rule.
#[derive(Debug)]
pub struct ChannelSubscription {
    /// The full name of the channel, with no key.
    pub channel: String,
    /// The key; `None` when the `chsub` had no `:`.
    pub key: Option<String>,
    /// The definition of the channel at the `chsub`: its rules hold for the life of the subscription. When the service
    /// gives another definition, or none, the subscription ends (`Hub::recheck_channel_defs`).
    pub def: ChannelDef,
    /// The serial of the subscription, unique in its connection: a queued message is for this serial only, never for a
    /// later subscription that took the same id.
    pub(crate) serial: u64,
    /// The bucket of its client publishes: `publishPerSecond` with a burst of two times it (spec 9.1), on the hub's clock.
    pub(crate) bucket: TokenBucket,
    /// The state of its `publish` function rule.
    pub(crate) publish: PublishState,
    _entry: TableEntry,
}

impl ChannelSubscription {
    /// The subscription `sub` (with the serial `serial`) of `connection`, added to `table` with a link to `queue`. Its
    /// bucket has the rate of `def` (else `default_rate`) and starts full at `now`.
    pub(crate) fn new(
        table: &Arc<ChannelTable>,
        (connection, sub, serial): (u64, &str, u64),
        def: ChannelDef,
        key: Option<String>,
        queue: &Arc<ChannelQueue>,
        (default_rate, now): (u32, Duration),
    ) -> ChannelSubscription {
        let entry = table.insert(&def.name, key.as_deref(), (connection, sub, serial), queue);
        let rate = def.publish_per_second.unwrap_or(default_rate);
        let bucket = TokenBucket::new(rate, rate.saturating_mul(2), now);
        ChannelSubscription { channel: def.name.clone(), key, def, serial, bucket, publish: PublishState::Unchecked, _entry: entry }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::{Value, json};

    use super::{ChannelQueue, ChannelTable, Published};

    fn message(data: i64) -> Arc<Published> {
        Arc::new(Published { data: Arc::new(json!(data)), from: None, at: 7 })
    }

    fn chmsg(id: &str, data: i64) -> Value {
        json!({"t": "chmsg", "id": id, "data": data, "from": null, "at": 7})
    }

    fn gap(id: &str, dropped: u64) -> Value {
        json!({"t": "chgap", "id": id, "dropped": dropped})
    }

    /// The frames of a drain of `queue` as JSON, with `live` as the test of a live subscription.
    fn drain(queue: &ChannelQueue, live: impl Fn(&str, u64) -> bool) -> Vec<Value> {
        queue.drain(live).iter().map(|frame| serde_json::to_value(frame).unwrap()).collect()
    }

    /// Plan ruling 16: a link whose queue is gone (a connection that ended with no removal) is removed by the next walk
    /// of the table, and the later drop of its entry does no harm. The twin: a live link stays.
    #[test]
    fn a_dead_link_is_removed_by_the_next_walk() {
        let table = Arc::new(ChannelTable::default());
        let live = Arc::new(ChannelQueue::new(4));
        let dead = Arc::new(ChannelQueue::new(4));
        let _live_entry = table.insert("notes.feed", Some("k"), (1, "h1", 0), &live);
        let dead_entry = table.insert("notes.feed", Some("k"), (2, "h1", 0), &dead);
        assert_eq!(table.link_count("notes.feed", Some("k")), 2);
        drop(dead);
        let queues = table.queues("notes.feed", Some("k"));
        assert_eq!(queues.iter().map(|link| (link.connection, link.sub.as_str())).collect::<Vec<_>>(), vec![(1, "h1")]);
        assert_eq!(table.link_count("notes.feed", Some("k")), 1);
        drop(dead_entry);
        assert_eq!(table.link_count("notes.feed", Some("k")), 1);
        assert_eq!(table.link_count("notes.feed", None), 0, "a key is its own entry");
    }

    /// Plan ruling 8: a full queue drops its oldest message and counts it for that message's subscription; the `chgap` of
    /// a subscription comes just before its next `chmsg`, and the count of another subscription stays until its own.
    #[test]
    fn a_full_queue_counts_the_drops_of_each_subscription() {
        let queue = ChannelQueue::new(2);
        queue.push("a", 1, message(1));
        queue.push("b", 2, message(2));
        queue.push("a", 1, message(3));
        queue.push("a", 1, message(4));
        let live = |_: &str, _: u64| true;
        assert_eq!(drain(&queue, live), vec![gap("a", 1), chmsg("a", 3), chmsg("a", 4)]);
        assert!(drain(&queue, live).is_empty());
        queue.push("b", 2, message(5));
        assert_eq!(drain(&queue, live), vec![gap("b", 1), chmsg("b", 5)]);
        queue.push("b", 2, message(6));
        assert_eq!(drain(&queue, live), vec![chmsg("b", 6)], "the count went to 0");
    }

    /// A message of a subscription that ended (its serial is no longer live, also when a new subscription took its id) is
    /// dropped with its count.
    #[test]
    fn the_messages_of_an_ended_subscription_are_dropped() {
        let queue = ChannelQueue::new(1);
        queue.push("a", 1, message(1));
        queue.push("a", 1, message(2));
        queue.push("b", 3, message(3));
        let only_new_a = |id: &str, serial: u64| id == "a" && serial == 2;
        assert!(drain(&queue, only_new_a).is_empty());
        queue.push("a", 2, message(4));
        assert_eq!(drain(&queue, only_new_a), vec![chmsg("a", 4)], "no chgap of the old serial");
    }

    /// The drop of the last entry of a channel and key removes the entry of the map.
    #[test]
    fn the_drop_of_an_entry_removes_its_link() {
        let table = Arc::new(ChannelTable::default());
        let queue = Arc::new(ChannelQueue::new(4));
        let entry = table.insert("notes.feed", None, (1, "h1", 0), &queue);
        assert_eq!(table.link_count("notes.feed", None), 1);
        drop(entry);
        assert_eq!(table.link_count("notes.feed", None), 0);
        assert!(table.links().is_empty());
    }
}
