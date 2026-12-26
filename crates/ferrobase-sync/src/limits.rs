//! The limits of the sync server: the size of a frame, the number of connections, the rate of messages,
//! and the time of a silent connection (spec 2a, section 10); the bounds of the prefetch and of key
//! subscriptions (spec 2b, sections 9.5, 10.3 and 14); and the settings that a hub takes ([`HubConfig`]),
//! with the origins that may open a socket.
use std::time::Duration;

/// The largest text frame that a client can send: 1 MiB. The WebSocket layer checks it before it reads
/// the frame, and a larger frame closes the socket with 1009.
pub const MAX_FRAME_BYTES: usize = 1_048_576;

/// The most connections that one hub holds, all users together (`--max-connections`). An upgrade
/// beyond it gets HTTP 503. A connection counts from its upgrade, before `hello`.
pub const MAX_CONNECTIONS: usize = 10_000;

/// The most connections that one user holds (`--max-connections-per-user`). A `hello` beyond it gets an
/// `error` with the code `too_many_connections`, and the socket closes with 1013.
pub const MAX_CONNECTIONS_PER_USER: usize = 32;

/// The most sockets that the server closes at once (`--max-closing-sockets`): each sends its close frame
/// (at most 500 ms), then waits for the client's close frame or reads and drops the rest of a frame over the
/// limit (at most 2 s), after it stopped counting in the connection limits. A socket that the server closes when all are taken gets no wait: the
/// server tries its close frame once, with no wait, and drops the socket (the client can see a reset and no
/// close code). So the server holds at most `max_connections + max_closing_sockets` WebSockets.
pub const MAX_CLOSING_SOCKETS: usize = 1024;

/// The messages per second that one connection may send, in the long run: the refill rate of its token bucket.
pub const RATE_PER_SECOND: u32 = 50;

/// The messages that one connection may send in a burst: the size of its token bucket.
pub const RATE_BURST: u32 = 200;

/// The server sends a WebSocket ping this often. A browser answers it with no code of the page.
pub const PING_INTERVAL: Duration = Duration::from_secs(30);

/// A connection that sent no frame for this long is closed with 4000. A WebSocket pong counts as a
/// frame. Before a valid `hello`, [`PRE_HELLO_TIMEOUT`] applies instead.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(75);

/// A socket that has sent no valid `hello` this long after it opened is closed with 4000 (reason
/// `no_hello`), whatever it sent meanwhile. A client sends `hello` at once, so this is far longer than a
/// real client needs, and far shorter than the idle time: a socket with no user costs a place of the
/// total limit.
pub const PRE_HELLO_TIMEOUT: Duration = Duration::from_secs(10);

/// A dirty live aggregate runs its query again when this time has passed since its last query, never
/// earlier (spec section 8.5): one aggregate runs at most 4 queries a second, however many commits come.
/// The binary's hidden test flag `--aggregate-interval-ms` changes it.
pub const AGGREGATE_INTERVAL: Duration = Duration::from_millis(250);

/// The window of the change signals of one connection: the first commit that touches a watched collection opens it,
/// and at its end each watch with such a commit gets one `changed` frame.
pub const SIGNAL_WINDOW: Duration = Duration::from_millis(250);

/// The most values in the set of one key subscription (spec section 9.2). A value given twice counts once.
pub const MAX_KEY_VALUES: usize = 10_000;

/// The most bytes of value text in the set of one key subscription (spec section 9.2): 1 MiB.
pub const MAX_KEY_SET_BYTES: usize = 1_048_576;

/// The most key values of all key subscriptions of one connection (spec section 9.5). A value with no rows
/// counts too.
pub const MAX_CONNECTION_KEY_VALUES: usize = 100_000;

/// The most rows of one subscription that get an `expanded` in one commit (spec section 10.3); the `change`
/// frames of the other rows go out without.
pub const MAX_PREFETCH_ROWS: usize = 100;

/// The most live subscriptions with `search` of one connection (1d spec section 10.4): each costs one query for each
/// commit that changes its collection. More is `too_many_subscriptions`.
pub const MAX_SEARCH_SUBSCRIPTIONS: usize = 8;

/// The most calls of one connection that have no answer yet (`rpc.maxInFlight`). A `call` beyond it gets
/// `too_many_calls`.
pub const MAX_CALLS_IN_FLIGHT: usize = 16;

/// The longest time that a server function runs by default: the wall backstop of the call limit
/// (`serverCode.callWallLimitMs`, ruling 16 of g88), three times the CPU limit of 10 seconds.
pub const CALL_LIMIT: Duration = ferrobase_data::call_backstop(Duration::from_secs(10));

/// The most channel subscriptions of one connection (`channels.maxSubscriptions`). A `chsub` beyond it gets
/// `too_many_channels`.
pub const MAX_CHANNELS: usize = 64;

/// The largest message that a client can publish to a channel by default (`channels.maxBytes`): 16 KiB. A larger
/// `data` gets `message_too_large`.
pub const CHANNEL_MESSAGE_BYTES: usize = 16_384;

/// The highest value that `channels.maxBytes` can take: 64 KiB.
pub const MAX_CHANNEL_MESSAGE_BYTES: usize = 65_536;

/// The messages that a client can publish to one channel subscription in each second by default
/// (`channels.publishPerSecond`).
pub const CHANNEL_PUBLISH_PER_SECOND: u32 = 10;

/// The highest value that `channels.publishPerSecond` can take.
pub const MAX_CHANNEL_PUBLISH_PER_SECOND: u32 = 50;

/// The messages that the queue of one connection holds for its channel subscriptions (`channels.queueMessages`).
/// When it is full, the oldest messages are dropped and a `chgap` tells the count.
pub const CHANNEL_QUEUE: usize = 256;

/// The longest key of a channel subscription, in bytes: the text after the `:` of a `chsub`.
pub const MAX_CHANNEL_KEY_BYTES: usize = 128;

/// What a hub bounds. `Limits::default()` has the values of the spec; the binary changes the two
/// connection limits, and with hidden test flags the keepalive times and the aggregate interval; only
/// tests change the others.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    /// The largest text frame in bytes ([`MAX_FRAME_BYTES`]).
    pub max_frame_bytes: usize,
    /// The most connections in all ([`MAX_CONNECTIONS`]).
    pub max_connections: usize,
    /// The most connections of one user ([`MAX_CONNECTIONS_PER_USER`]).
    pub max_connections_per_user: usize,
    /// The most sockets that the server closes at once ([`MAX_CLOSING_SOCKETS`]).
    pub max_closing_sockets: usize,
    /// The refill of the message bucket in messages per second ([`RATE_PER_SECOND`]).
    pub rate_per_second: u32,
    /// The size of the message bucket ([`RATE_BURST`]).
    pub rate_burst: u32,
    /// The time between the WebSocket pings of the server ([`PING_INTERVAL`]).
    pub ping_interval: Duration,
    /// The silence after which a connection closes ([`IDLE_TIMEOUT`]).
    pub idle_timeout: Duration,
    /// The time from its open in which a socket must send a valid `hello` ([`PRE_HELLO_TIMEOUT`]).
    pub pre_hello_timeout: Duration,
    /// The commits that one connection's channel holds ([`crate::server::COMMIT_BUFFER`]).
    pub commit_buffer: usize,
    /// The change-feed queries that run at once ([`crate::server::FEED_QUERY_PERMITS`]).
    pub feed_queries: usize,
    /// The queries of `sub` that run at once ([`crate::server::SUB_QUERY_PERMITS`]).
    pub sub_queries: usize,
    /// The re-runs of live aggregates whose queries run at once ([`crate::server::AGGREGATE_QUERY_PERMITS`]).
    pub aggregate_queries: usize,
    /// The least time between two queries of one live aggregate ([`AGGREGATE_INTERVAL`]). Zero runs a
    /// dirty aggregate at the first free turn of its connection's loop.
    pub aggregate_interval: Duration,
    /// The window of the change signals of a connection ([`SIGNAL_WINDOW`]). Zero ends it at the next turn of the
    /// connection's loop.
    pub signal_window: Duration,
    /// The bounds of one `expanded` (spec section 10.4): the most children of one parent in a back node
    /// ([`ferrobase_data::MAX_BACK_RELATION_ROWS`]) and the most bytes of all nodes
    /// ([`ferrobase_data::ExpandLimits::default`]). A node above a bound is left out. Tests use small bounds.
    /// A node has at most `snapshot_rows` rows, or `node_rows` when it is smaller ([`Limits::expand_limits`]).
    pub expand: ferrobase_data::ExpandLimits,
    /// When false, no frame has `expanded`: the server reads no related rows, and the client gets them
    /// through its key subscriptions. The paths of a `sub` are still checked.
    pub prefetch: bool,
    /// The most rows of one subscription that get an `expanded` in one commit ([`MAX_PREFETCH_ROWS`]).
    pub prefetch_rows: usize,
    /// The most values in the set of one key subscription ([`MAX_KEY_VALUES`]).
    pub key_values: usize,
    /// The most bytes of value text in the set of one key subscription ([`MAX_KEY_SET_BYTES`]).
    pub key_set_bytes: usize,
    /// The most key values of all key subscriptions of one connection ([`MAX_CONNECTION_KEY_VALUES`]).
    pub connection_key_values: usize,
    /// The most rows of one snapshot ([`ferrobase_data::MAX_SNAPSHOT_ROWS`]); `ready` tells it as `maxSnapshotRows`.
    /// The database refuses a larger answer with its own `RowLimits` (`ferrobase_data::Options::row_limits`): give
    /// it [`Limits::row_limits`]. A test server takes a small limit, so that its tests reach it with a few rows.
    /// It also bounds the rows that one subscription of a dependent collection holds (the rows of its snapshot, and
    /// the rows that its `keyed` answers and its change feed add; a subscription with `search` the same), and the
    /// rows of one node of an `expanded`.
    pub snapshot_rows: usize,
    /// The most entries of a delta ([`ferrobase_data::MAX_DELTA_ENTRIES`]); a larger one falls back to a snapshot. As
    /// `snapshot_rows`, the database applies it.
    pub delta_entries: usize,
    /// The most live subscriptions with `search` of one connection ([`MAX_SEARCH_SUBSCRIPTIONS`]).
    pub search_subscriptions: usize,
    /// The budget of each answer of a search, in progress-handler operations ([`ferrobase_data::MAX_SEARCH_OPS`], 1d
    /// spec section 8.7): the snapshot of a `sub`, and each query of a live search. Tests use a small budget.
    pub search_ops: u64,
    /// The most calls of one connection that have no answer yet ([`MAX_CALLS_IN_FLIGHT`]).
    pub max_calls_in_flight: usize,
    /// The longest time that a server function runs: the wall backstop of the call limit ([`CALL_LIMIT`]); `ready` tells
    /// it as `callLimitMs`, with no change of the protocol version (owner answer Q11 of g88).
    pub call_limit: Duration,
    /// The most channel subscriptions of one connection ([`MAX_CHANNELS`]); `ready` tells it as `maxChannels`.
    pub max_channels: usize,
    /// The largest message that a client can publish ([`CHANNEL_MESSAGE_BYTES`]); `ready` tells it as `maxChannelBytes`.
    pub channel_message_bytes: usize,
    /// The messages that a client can publish to one channel subscription in each second ([`CHANNEL_PUBLISH_PER_SECOND`]).
    pub channel_publish_per_second: u32,
    /// The messages that the queue of one connection holds for its channels ([`CHANNEL_QUEUE`]).
    pub channel_queue: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_frame_bytes: MAX_FRAME_BYTES,
            max_connections: MAX_CONNECTIONS,
            max_connections_per_user: MAX_CONNECTIONS_PER_USER,
            max_closing_sockets: MAX_CLOSING_SOCKETS,
            rate_per_second: RATE_PER_SECOND,
            rate_burst: RATE_BURST,
            ping_interval: PING_INTERVAL,
            idle_timeout: IDLE_TIMEOUT,
            pre_hello_timeout: PRE_HELLO_TIMEOUT,
            commit_buffer: crate::server::COMMIT_BUFFER,
            feed_queries: crate::server::FEED_QUERY_PERMITS,
            sub_queries: crate::server::SUB_QUERY_PERMITS,
            aggregate_queries: crate::server::AGGREGATE_QUERY_PERMITS,
            aggregate_interval: AGGREGATE_INTERVAL,
            signal_window: SIGNAL_WINDOW,
            expand: ferrobase_data::ExpandLimits::default(),
            prefetch: true,
            prefetch_rows: MAX_PREFETCH_ROWS,
            key_values: MAX_KEY_VALUES,
            key_set_bytes: MAX_KEY_SET_BYTES,
            connection_key_values: MAX_CONNECTION_KEY_VALUES,
            snapshot_rows: ferrobase_data::MAX_SNAPSHOT_ROWS,
            delta_entries: ferrobase_data::MAX_DELTA_ENTRIES,
            search_subscriptions: MAX_SEARCH_SUBSCRIPTIONS,
            search_ops: ferrobase_data::MAX_SEARCH_OPS,
            max_calls_in_flight: MAX_CALLS_IN_FLIGHT,
            call_limit: CALL_LIMIT,
            max_channels: MAX_CHANNELS,
            channel_message_bytes: CHANNEL_MESSAGE_BYTES,
            channel_publish_per_second: CHANNEL_PUBLISH_PER_SECOND,
            channel_queue: CHANNEL_QUEUE,
        }
    }
}

impl Limits {
    /// The row limits that the database of the hub must have (`ferrobase_data::Options::row_limits`).
    #[must_use]
    pub fn row_limits(&self) -> ferrobase_data::RowLimits {
        ferrobase_data::RowLimits { snapshot_rows: self.snapshot_rows, delta_entries: self.delta_entries }
    }

    /// The bounds of one `expanded`: those of `expand`, with at most `snapshot_rows` rows in one node. A test can
    /// give `expand.node_rows` a smaller bound of its own, to leave out nodes while the roots stay under the limit.
    #[must_use]
    pub fn expand_limits(&self) -> ferrobase_data::ExpandLimits {
        ferrobase_data::ExpandLimits { node_rows: self.expand.node_rows.min(self.snapshot_rows), ..self.expand }
    }
}

/// What `Hub::with_config` takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubConfig {
    /// The limits.
    pub limits: Limits,
    /// The origins that may open a socket, in addition to `localhost`, `127.0.0.1` and `[::1]` (any port) when
    /// `local_origins` is true.
    pub allowed_origins: Vec<AllowedOrigin>,
    /// Whether an origin whose host is `localhost`, `127.0.0.1` or `[::1]`, with any port, may open a socket (the
    /// default). `ferrobase dev` turns it off and lists the origins of its listener (spec 13 of part 5e).
    pub local_origins: bool,
    /// How long the database keeps a write key. The hub only reports it in `ready.limits`: the database
    /// (`ferrobase_data::Options::write_key_retention`) does the trim, so give both the same value.
    pub write_key_retention: Duration,
    /// Whether a `hello` is checked against the current generation (its schema version and build), and whether
    /// `Hub::close_stale` closes a stale socket. On by default; `ferrobase dev` turns it off.
    pub generation_checks: bool,
}

impl Default for HubConfig {
    fn default() -> Self {
        HubConfig {
            limits: Limits::default(),
            allowed_origins: Vec::new(),
            local_origins: true,
            write_key_retention: ferrobase_data::DEFAULT_WRITE_KEY_RETENTION,
            generation_checks: true,
        }
    }
}

/// A token bucket with whole tokens and an explicit clock: the caller passes the time, so a test controls it.
///
/// The bucket holds at most `burst` tokens and starts full; it gains `rate` tokens each second. One
/// message takes one token. The count is in millionths of a token, in integers, so the result is exact.
#[derive(Debug, Clone)]
pub struct TokenBucket {
    /// Millionths of a token.
    tokens: u64,
    capacity: u64,
    rate: u64,
    last: Duration,
}

const MILLIONTHS: u64 = 1_000_000;

impl TokenBucket {
    /// A full bucket of `burst` tokens that refills `rate_per_second` tokens each second. `now` is the
    /// time on the caller's clock, which only has to grow; its zero point does not matter.
    #[must_use]
    pub fn new(rate_per_second: u32, burst: u32, now: Duration) -> TokenBucket {
        let capacity = u64::from(burst) * MILLIONTHS;
        TokenBucket { tokens: capacity, capacity, rate: u64::from(rate_per_second), last: now }
    }

    /// Takes one token at time `now` and returns true, or returns false when the bucket has none (nothing
    /// is taken then). A `now` before the last one counts as no time passed.
    pub fn try_take(&mut self, now: Duration) -> bool {
        let elapsed = now.saturating_sub(self.last);
        self.last = self.last.max(now);
        // Millionths of a second times tokens per second is millionths of a token.
        let gained = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX).saturating_mul(self.rate);
        self.tokens = self.tokens.saturating_add(gained).min(self.capacity);
        match self.tokens.checked_sub(MILLIONTHS) {
            Some(left) => {
                self.tokens = left;
                true
            }
            None => false,
        }
    }
}

/// Why an origin does not parse.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum OriginError {
    /// The text does not start with `http://` or `https://`.
    #[error("an origin starts with http:// or https://: \"{0}\"")]
    Scheme(String),
    /// The origin has a path, a query, a fragment or a user part, a wildcard or a character that no host has.
    #[error("an origin is a scheme, a host and an optional port, with nothing else: \"{0}\"")]
    Form(String),
    /// The host is empty.
    #[error("the origin has no host: \"{0}\"")]
    Host(String),
    /// The port is not a number from 1 to 65535.
    #[error("the port of the origin is not a number from 1 to 65535: \"{0}\"")]
    Port(String),
}

/// One origin that may open a socket: a scheme (`http` or `https`), a host and a port, as the browser
/// sends them in the `Origin` header. Two origins are equal when the scheme, the host (case does not
/// count) and the port are equal; a port that is the default of the scheme (80, 443) and no port are the
/// same. There is no wildcard and no pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllowedOrigin {
    https: bool,
    host: String,
    /// The port, or `None` for the default port of the scheme.
    port: Option<u16>,
}

impl AllowedOrigin {
    /// Parses `scheme://host` or `scheme://host:port` (a host can be an IPv6 address in brackets).
    ///
    /// # Errors
    ///
    /// A text with another scheme, a path (also a trailing `/`), a query, a fragment, a user part, a
    /// wildcard, an empty host or a port that is not a number from 1 to 65535.
    pub fn parse(text: &str) -> Result<AllowedOrigin, OriginError> {
        let (https, rest) = match (text.strip_prefix("http://"), text.strip_prefix("https://")) {
            (Some(rest), _) => (false, rest),
            (None, Some(rest)) => (true, rest),
            (None, None) => return Err(OriginError::Scheme(text.to_string())),
        };
        if rest.is_empty() {
            return Err(OriginError::Host(text.to_string()));
        }
        // Only these characters can be in a host, a port or the brackets of an IPv6 address: a `/`, `?`, `#`, `@`,
        // `*`, a space or a control character is refused before anything else is read.
        if !rest.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']')) {
            return Err(OriginError::Form(text.to_string()));
        }
        let (host, port) = match rest.strip_prefix('[') {
            Some(inner) => {
                let (host, after) = inner.split_once(']').ok_or_else(|| OriginError::Form(text.to_string()))?;
                if host.is_empty() || !host.chars().all(|c| c.is_ascii_hexdigit() || matches!(c, ':' | '.')) {
                    return Err(OriginError::Form(text.to_string()));
                }
                let port = match after {
                    "" => None,
                    _ => Some(after.strip_prefix(':').ok_or_else(|| OriginError::Form(text.to_string()))?),
                };
                (format!("[{host}]"), port)
            }
            None => match rest.split_once(':') {
                Some((host, port)) => (host.to_string(), Some(port)),
                None => (rest.to_string(), None),
            },
        };
        if host.is_empty() {
            return Err(OriginError::Host(text.to_string()));
        }
        if !host.starts_with('[') && host.contains(['[', ']']) {
            return Err(OriginError::Form(text.to_string()));
        }
        let port = match port {
            None => None,
            Some(port) => {
                let number = port.parse::<u16>().ok().filter(|number| *number != 0 && port.bytes().all(|b| b.is_ascii_digit()));
                Some(number.ok_or_else(|| OriginError::Port(text.to_string()))?)
            }
        };
        let default = if https { 443 } else { 80 };
        Ok(AllowedOrigin { https, host: host.to_ascii_lowercase(), port: port.filter(|port| *port != default) })
    }

    /// True when the `Origin` header value `header` is this origin. A value that does not parse as an
    /// origin (`null`, a path, a wildcard) is no match.
    #[must_use]
    pub fn matches(&self, header: &str) -> bool {
        AllowedOrigin::parse(header).is_ok_and(|origin| origin == *self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(milliseconds: u64) -> Duration {
        Duration::from_millis(milliseconds)
    }

    #[test]
    fn a_bucket_gives_its_burst_then_refuses() {
        let mut bucket = TokenBucket::new(5, 10, at(0));
        assert!((0..10).all(|_| bucket.try_take(at(0))), "the burst");
        assert!(!bucket.try_take(at(0)), "the eleventh");
        assert!(!bucket.try_take(at(0)), "a refusal takes nothing and gives nothing");
    }

    #[test]
    fn a_bucket_refills_at_its_rate_and_never_past_its_burst() {
        let mut bucket = TokenBucket::new(5, 10, at(1_000));
        assert!((0..10).all(|_| bucket.try_take(at(1_000))));
        // 5 tokens a second: 199 ms is 0.995 of a token, 200 ms is 1.
        assert!(!bucket.try_take(at(1_199)));
        assert!(bucket.try_take(at(1_200)));
        assert!(!bucket.try_take(at(1_200)));
        // One second gives 5 tokens; the refusal at 1 199 ms kept its fraction.
        assert_eq!((0..8).filter(|_| bucket.try_take(at(2_200))).count(), 5);
        // A long silence gives the burst and no more.
        assert_eq!((0..20).filter(|_| bucket.try_take(at(3_600_000))).count(), 10);
    }

    #[test]
    fn a_clock_that_goes_back_gives_no_tokens() {
        let mut bucket = TokenBucket::new(5, 1, at(10_000));
        assert!(bucket.try_take(at(10_000)));
        assert!(!bucket.try_take(at(0)));
        assert!(!bucket.try_take(at(10_100)), "the time since 10 000 ms is 100 ms, not 10 100 ms");
        assert!(bucket.try_take(at(10_200)));
    }

    #[test]
    fn the_defaults_are_the_values_of_the_spec() {
        let limits = Limits::default();
        assert_eq!(limits.max_frame_bytes, 1_048_576);
        assert_eq!((limits.max_connections, limits.max_connections_per_user, limits.max_closing_sockets), (10_000, 32, 1024));
        assert_eq!((limits.rate_per_second, limits.rate_burst), (50, 200));
        assert_eq!((limits.ping_interval, limits.idle_timeout), (Duration::from_secs(30), Duration::from_secs(75)));
        assert_eq!((limits.commit_buffer, limits.feed_queries, limits.sub_queries, limits.aggregate_queries), (1024, 4, 8, 4));
        assert_eq!((limits.aggregate_interval, AGGREGATE_INTERVAL), (Duration::from_millis(250), Duration::from_millis(250)));
    }
}
