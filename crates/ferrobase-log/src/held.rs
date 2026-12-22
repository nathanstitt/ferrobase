//! The hold: the most verbose level of each target, fixed in code. A record above the level of its target reaches no
//! output, whatever `RUST_LOG` or `log.sqliteLevel` says.
//!
//! The hold fails closed. Only our own targets (prefix `ferrobase`: the module paths `ferrobase_*` and the binary
//! `ferrobase`) log at `TRACE`. Each other target is held above `DEBUG`: a dependency can write the payload of a
//! connection at `TRACE` (`tungstenite` 0.29 writes each frame with its payload, and the dev socket's `hello` frame holds
//! the session secret; `reqwest` 0.13 writes the raw socket bytes with `connection_verbose`), and a new dependency can do
//! the same. Some targets are held lower ([`CAPS`]).
//!
//! The table is a `const`: no setting changes it. [`Hold`] is the outermost layer of each subscriber, so a held record
//! reaches no layer (stderr, the log database, Sentry, the layer of a test); the delivery filter reads the same table
//! ([`crate::filter::DeliveryFilter`]), so a delivery holds it also in a subscriber with no [`Hold`]. A record of the
//! `log` crate is asked with its real target (`tracing_log`), so the hold applies to it too.
//!
//! A target matches an entry when it starts with it, as in `EnvFilter`.

use tracing::level_filters::LevelFilter;
use tracing::subscriber::Interest;
use tracing::{Level, Metadata, Subscriber};
use tracing_subscriber::layer::{Context, Layer};

/// The prefixes of our own targets: each level passes. Each target of our code starts with `ferrobase` (the module
/// paths, and each `target:` that our code names).
const OWN: &[&str] = &["ferrobase"];

/// The prefixes of targets of other crates that may log at `TRACE`. Each entry needs a comment that says why its `TRACE`
/// records hold no payload, no secret and no address of a connection. Empty: no dependency needs it yet.
const ALLOWED: &[&str] = &[];

/// The most verbose level of a target of another crate that no entry below names.
const FOREIGN: Level = Level::DEBUG;

/// The targets held below [`FOREIGN`]. An entry can only be stricter than `DEBUG`.
const CAPS: &[(&str, Level)] = &[
    // A `debug` record of a handshake holds the host name of a server, and a `warn` record of a failed server
    // handshake holds bytes of the client (an illegal SNI host name). The `error` records of rustls 0.23.48 ("traffic
    // keys exhausted") hold no byte of a connection.
    ("rustls", Level::ERROR),
    // With its feature `tracing` (off today), lettre 0.11 writes each SMTP command at `DEBUG`, the `AUTH` line with
    // the credentials included.
    ("lettre", Level::INFO),
];

/// The most verbose level that the target `target` may log at.
#[must_use]
pub fn max_level(target: &str) -> Level {
    if let Some((_, cap)) = CAPS.iter().find(|(prefix, _)| target.starts_with(prefix)) {
        return *cap;
    }
    if OWN.iter().chain(ALLOWED).any(|prefix| target.starts_with(prefix)) {
        return Level::TRACE;
    }
    FOREIGN
}

/// True when the hold lets a span or an event of `meta` pass.
#[must_use]
pub fn passes(meta: &Metadata<'_>) -> bool {
    *meta.level() <= max_level(meta.target())
}

/// The layer of the hold: the outermost layer of a subscriber. It refuses each span and event that [`passes`] refuses,
/// before each other layer sees it.
///
/// Its level hint is the hint of the subscriber under it when it is built ([`Hold::over`]). The hold only refuses, so
/// it must not raise the level of the subscriber (`LevelFilter::current()`, and the level of the `log` bridge that
/// `init` sets from it). A layer with no hint (`None`) would raise it to `TRACE`: over per-layer filters,
/// `tracing-subscriber` reads `None` as "no limit". `Layered` takes the higher of the two hints, so the hint of the
/// layers under it at each moment still counts: a delivery that opens later at a lower level raises the level as before,
/// and the hold hides no record that they ask for. A subscriber whose hint is `None` gives `None` here too.
///
/// Precondition: no hint of the layers under it goes from `Some` to `None` after the build. `Layered` would then take
/// `max(Some(x), None)`, which is `Some(x)`, and cap the level at `x`. Each subscriber that we build keeps the kind of
/// its hint (EnvFilter, the route filter and the delivery filter always give `Some`; a filter with no hint gives `None`
/// from the start).
#[derive(Debug, Clone, Copy)]
pub struct Hold {
    hint: Option<LevelFilter>,
}

impl Hold {
    /// The hold to put over the subscriber `inner`, with its level hint now.
    #[must_use]
    pub fn over<S: Subscriber>(inner: &S) -> Hold {
        Hold { hint: inner.max_level_hint() }
    }
}

impl<S: Subscriber> Layer<S> for Hold {
    fn max_level_hint(&self) -> Option<LevelFilter> {
        self.hint
    }

    fn register_callsite(&self, meta: &'static Metadata<'static>) -> Interest {
        if passes(meta) { Interest::always() } else { Interest::never() }
    }

    fn enabled(&self, meta: &Metadata<'_>, _ctx: Context<'_, S>) -> bool {
        passes(meta)
    }
}
