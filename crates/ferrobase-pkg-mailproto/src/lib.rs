//! The mail package of Ferrobase (`mailproto`): SMTP in and out, submission, IMAP and the mail data of an app. This crate
//! holds the declaration of the package, its four registries, its settings and the text values of its collections. The
//! listener `smtp` (port 25) serves the SMTP session of inbound mail (mail-3, Task 13). The other three listeners are
//! placeholders that close each connection until the tasks that serve them land (plan ruling 4).
#![forbid(unsafe_code)]

pub mod after_commit;
pub mod auth_results;
pub mod dns;
pub mod dnsbl;
pub mod extract;
pub mod filters;
pub mod folders;
pub mod follower;
pub mod http;
pub mod ids;
pub mod inbound;
pub mod instance;
pub mod members;
pub mod model;
mod offboard;
pub mod push_batch;
pub mod quota;
pub mod reconcile;
pub mod registries;
pub mod route;
mod rows;
pub mod seed;
pub mod settings;
pub mod smtp;
pub mod store;
#[cfg(feature = "test-support")]
pub mod test_support;
#[cfg(feature = "test-support")]
pub mod testnet;
pub mod threads;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use axum::Router;
use ferrobase_data::{OffboardCounts, OffboardError};
use ferrobase_listen::{Conn, Handler, ListenLimits, Listener};
use ferrobase_packages::manifest::ConfigType;
use ferrobase_packages::offboard::OffboardContext;
use ferrobase_packages::package_data::DataError;
use ferrobase_packages::rust::{
    AuditDecl, AuditReaders, CapabilitiesDecl, EmbeddedMigration, KeyDecl, ListenerDecl, ListenerTls, PackageDecl,
};
use ferrobase_packages::rust_package::{
    BoundListener, PackageContext, PackageError, PackageFuture, PackageHandle, RustPackage, SeedContext,
};
use tokio::io::AsyncWriteExt as _;

use extract::adapter::ExtractAdapter;
use extract::job::start_extract_task;
pub use instance::MailInstance;
pub use offboard::{TARGET_GUEST, TARGET_NO_MAILBOX};
pub use registries::{BEFORE_SEND, DELIVERED, EXTRACT, FILTERS};
pub use settings::{MailSettings, SettingError};
use smtp::InboundHandler;

/// A setting key of the declaration.
const fn key(key: &'static str, key_type: ConfigType, default: Option<&'static str>, description: &'static str) -> KeyDecl {
    KeyDecl { key, key_type, default, description }
}

/// A secret of the declaration: a text with no default.
const fn secret(key: &'static str, description: &'static str) -> KeyDecl {
    KeyDecl { key, key_type: ConfigType::String, default: None, description }
}

const STRING: ConfigType = ConfigType::String;
const INT: ConfigType = ConfigType::Int;
const BOOL: ConfigType = ConfigType::Bool;
const DURATION: ConfigType = ConfigType::Duration;

/// The declaration of `mailproto` (spec 6.1, plan rulings 4 and 60). A list, a number and an enum are `String` keys that
/// [`MailSettings`] parses (ruling 3). `extract.processes` and `extract.maxMemoryMb` are not keys (ruling 24).
pub const DECL: PackageDecl = PackageDecl {
    name: "mailproto",
    version: env!("CARGO_PKG_VERSION"),
    crate_name: env!("CARGO_PKG_NAME"),
    description: "SMTP, submission and IMAP for the mail of an app, with its domains, mailboxes and messages",
    peer_versions: &[],
    schema: Some(include_str!("../schema.compiled.json")),
    migrations: &[EmbeddedMigration { name: "0001_mail.sql", sql: include_str!("../migrations/0001_mail.sql") }],
    private_tables: &[
        "_mailproto_dkim_keys",
        "_mailproto_queue",
        "_mailproto_queue_rcpts",
        "_mailproto_imap_folders",
        "_mailproto_imap_uids",
        "_mailproto_imap_vanished",
        "_mailproto_send_log",
        "_mailproto_mta_sts",
        "_mailproto_webhook_events",
        "_mailproto_cursors",
        "_mailproto_after_commit",
    ],
    registries: &[FILTERS, DELIVERED, BEFORE_SEND, EXTRACT],
    config: &[
        key("hostname", STRING, None, "The DNS name of the mail server: the MX target, the EHLO name and a TLS name"),
        key("outbound", STRING, None, "How mail leaves: direct, relay or postmark"),
        key("inbound", STRING, Some("\"smtp\""), "How mail comes in: smtp or webhook"),
        key("maxMessageBytes", INT, Some("26214400"), "The most bytes of one message"),
        key("spoolBudget", INT, Some("419430400"), "The most bytes of all SMTP spool files at one time (at least maxMessageBytes)"),
        key("spoolFreeMargin", INT, Some("1073741824"), "The free disk bytes of the files root below which DATA and BDAT get 452"),
        key("maxRecipients", INT, Some("100"), "The most recipients of one SMTP transaction"),
        key("maxReceivedHeaders", INT, Some("100"), "The most Received headers of one message (a loop check)"),
        key("maxIndexedParts", INT, Some("256"), "The most parts of one message in its part list"),
        key("maxIndexedTextBytes", INT, Some("1048576"), "The most bytes of the search text of one message"),
        key("extractInlineBytes", INT, Some("2097152"), "The most bytes of a part whose text is extracted at receipt"),
        key("defaultQuotaMb", INT, Some("10240"), "The quota of a mailbox with no quota of its own, in MiB (0: none)"),
        key("plusSeparator", STRING, Some("\"+\""), "The separator of a sub-address (empty: off)"),
        key("threadSubjectDays", INT, Some("60"), "The days in which a message with the same subject joins a thread"),
        key("smtpIdle", DURATION, Some("\"5m\""), "The idle limit of an SMTP connection"),
        key("imapIdle", DURATION, Some("\"30m\""), "The idle limit of an IMAP connection"),
        key("imapSessionsPerUser", INT, Some("20"), "The most IMAP sessions of one user"),
        key("imapFetchBatch", INT, Some("1000"), "The most messages of one FETCH batch"),
        key("qresyncRetention", DURATION, Some("\"30d\""), "How long the expunged UIDs are kept for QRESYNC"),
        key("listen.maxConnections", INT, Some("1024"), "The most open connections of one listener"),
        key("listen.maxPerAddress", INT, Some("32"), "The most open connections of one client address"),
        key(
            "dns.servers",
            STRING,
            None,
            "The DNS servers, with a comma between (none: the system resolvers); with outboundDane they must pass DNSSEC records (RRSIG)",
        ),
        key("dnsbl.zones", STRING, Some("\"\""), "The DNSBL zones, with a comma between"),
        key("dnsbl.action", STRING, Some("\"reject\""), "What a listed client gets: reject or score"),
        key("dnsbl.score", STRING, Some("\"5\""), "The score of a listed client when the action is score"),
        key("dmarcReject", STRING, Some("\"reject\""), "What a DMARC fail with p=reject gets: reject or junk"),
        key("arcTrustedSealers", STRING, Some("\"\""), "The ARC sealers that are trusted, with a comma between"),
        key("junkScore", STRING, Some("\"6\""), "A score above it gives the verdict junk"),
        key("rejectScore", STRING, Some("\"15\""), "A score above it gives the verdict reject"),
        key("filterFailure", STRING, Some("\"accept\""), "What a failed filter gives: accept or tempfail"),
        key("clamav.address", STRING, None, "The clamd address: tcp://host:port or unix:/path (none: off)"),
        key("clamav.timeout", DURATION, Some("\"30s\""), "The time limit of one clamd scan"),
        key("clamav.onError", STRING, Some("\"tempfail\""), "What a clamd failure gives: accept or tempfail"),
        key("rspamd.url", STRING, None, "The rspamd URL (none: off)"),
        key("rspamd.timeout", DURATION, Some("\"15s\""), "The time limit of one rspamd check"),
        key("rspamd.onError", STRING, Some("\"accept\""), "What an rspamd failure gives: accept or tempfail"),
        key("queue.concurrency", INT, Some("8"), "The most deliveries of the queue at one time"),
        key("queue.perDomain", INT, Some("2"), "The most deliveries to one domain at one time"),
        key("queue.warnAfter", DURATION, Some("\"4h\""), "The time after which the sender gets a delay notice"),
        key("queue.lifetime", DURATION, Some("\"5d\""), "The time after which a delivery that is not done bounces"),
        key("outboundBind4", STRING, None, "The IPv4 address of outbound connections"),
        key("outboundBind6", STRING, None, "The IPv6 address of outbound connections"),
        key("outboundIps", STRING, None, "The outbound IP addresses for SPF, with a comma between (none: the A and AAAA of hostname)"),
        key(
            "outboundDane",
            BOOL,
            Some("false"),
            "Use DANE for outbound TLS; the DNS servers must pass DNSSEC records (RRSIG), else signed zones fail",
        ),
        key("relay.host", STRING, None, "The host of the smarthost relay"),
        key("relay.port", INT, None, "The port of the relay (none: 465 for tls, else 587)"),
        key("relay.security", STRING, Some("\"starttls\""), "The TLS of the relay: starttls, tls or none"),
        key("relay.username", STRING, None, "The user name of the relay"),
        key("relay.pool", INT, Some("2"), "The most open relay connections"),
        key("relay.timeoutSeconds", INT, Some("30"), "The time limit of one relay operation, in seconds"),
        key("relay.spfInclude", STRING, None, "The SPF include of the relay"),
        key("postmark.messageStream", STRING, Some("\"outbound\""), "The Postmark message stream"),
        key("postmark.webhookSources", STRING, Some("\"\""), "The source addresses of the Postmark webhook, with a comma between"),
        key("sendLimit.recipients", INT, Some("100"), "The most recipients of one send"),
        key("sendLimit.userHour", INT, Some("500"), "The most recipients of one user in one hour"),
        key("sendLimit.userDay", INT, Some("2000"), "The most recipients of one user in one day"),
        key("sendLimit.deploymentDay", INT, Some("0"), "The most recipients of the deployment in one day (0: no limit)"),
        key("containment.enabled", BOOL, Some("true"), "Stop the sends of a user whose mail fails too much"),
        key("containment.window", DURATION, Some("\"24h\""), "The window of the containment count"),
        key("containment.minFailures", INT, Some("5"), "The fewest failures that can stop a user"),
        key("containment.share", STRING, Some("\"0.8\""), "The share of failures (0 to 1) that stops a user"),
        key("dkim.rotateDays", INT, Some("180"), "The days between two DKIM keys (0: no rotation)"),
        key("mtaSts.mode", STRING, Some("\"testing\""), "The MTA-STS mode: none, testing or enforce"),
        key("notifyBatch", DURATION, Some("\"2m\""), "The time in which new mail gives one notification"),
        key("extract.timeout", DURATION, Some("\"20s\""), "The time limit of the text extraction of one part"),
        key("extract.maxInputBytes", INT, Some("16777216"), "The most bytes of a part whose text is extracted"),
    ],
    secrets: &[
        secret("relay.password", "The password of the relay"),
        secret("postmark.serverToken", "The server token of Postmark"),
        secret("postmark.webhookSecret", "The secret of the Postmark webhook"),
        secret("rspamd.password", "The password of rspamd"),
    ],
    required: &["hostname", "outbound"],
    listeners: &[
        ListenerDecl { name: "smtp", port: 25, tls: ListenerTls::StartTls },
        ListenerDecl { name: "submission", port: 587, tls: ListenerTls::StartTls },
        ListenerDecl { name: "submissions", port: 465, tls: ListenerTls::Implicit },
        ListenerDecl { name: "imaps", port: 993, tls: ListenerTls::Implicit },
    ],
    top_level_paths: &[
        "/.well-known/mta-sts.txt",
        "/.well-known/autoconfig",
        "/mail/config-v1.1.xml",
        "/autodiscover/autodiscover.xml",
        "/Autodiscover/Autodiscover.xml",
    ],
    // Each path that names one file takes only itself; the paths below it go to the app (ruling 62).
    exact_paths: &["/.well-known/mta-sts.txt", "/mail/config-v1.1.xml", "/autodiscover/autodiscover.xml", "/Autodiscover/Autodiscover.xml"],
    capabilities: CapabilitiesDecl { fetch: &["*"], sql: false },
    has_seed: true,
    client: None,
    wrapped_tables: &[],
    // The history of each message: who read, flagged, moved, labelled or expunged it. After an expunge the readers of the
    // folder (the parent) read its rows. The readers of `folders` are the members of the mailbox, as for `states` (a
    // draft is shared by them), so the history of an expunged message stays member-only, also when managers read the
    // mailbox row (design of the audit log, section 5.2).
    audit: &[
        AuditDecl {
            collection: "states",
            fields: &["seen", "flagged", "answered", "deleted", "draft", "keywords", "folder"],
            redact: &[],
            parent: Some("folder"),
            readers: AuditReaders::Rule,
        },
        // The changes of the setup of mail. Each manager reads them (`Managers`), with the readers of the row.
        // Not `used_bytes` and `message_count`: each delivery changes them, which would flood the log.
        AuditDecl {
            collection: "mailboxes",
            fields: &["kind", "name", "display_name", "owner", "quota_bytes"],
            redact: &[],
            parent: None,
            readers: AuditReaders::Managers,
        },
        // Each field of the row: who got or lost which role.
        AuditDecl {
            collection: "members",
            fields: &["mailbox", "user", "group_id", "role"],
            redact: &[],
            parent: Some("mailbox"),
            readers: AuditReaders::Managers,
        },
        // Each field of the row, also the `rule` rows that the reconciler writes (by `system`).
        AuditDecl {
            collection: "addresses",
            // `closed` (G226): the log records who closed or reopened an address, and when.
            fields: &["local_part", "domain", "mailbox", "group_id", "source", "closed"],
            redact: &[],
            parent: Some("domain"),
            readers: AuditReaders::Managers,
        },
        // Not `checks` and `checked_at`: each DNS check changes them.
        AuditDecl {
            collection: "domains",
            fields: &["name", "status", "coverage", "inbound", "outbound"],
            redact: &[],
            parent: None,
            readers: AuditReaders::Managers,
        },
    ],
};

/// The mail package (spec 6.1, plan ruling 50).
///
/// `router` runs before `start` and makes the instance of its context; `start` gets it ([`Mail::state_for`]). A value of
/// the package is made for each list of the binary's packages; no `static` holds a state.
#[derive(Default)]
pub struct Mail {
    made: Arc<Mutex<Made>>,
}

/// The instance of a [`Mail`]. A stopped instance is held weakly: it holds its context, which holds the auth service,
/// and the offboard source of that auth service holds this `Mail`. So a strong hold after the stop would keep the auth
/// service and its database alive when the package does not start again. A new start without a new router (the routes
/// of the old router still hold the instance) gets the same instance back.
#[derive(Default)]
struct Made {
    /// The instance of the router or of the start that runs.
    live: Option<Arc<MailInstance>>,
    /// The instance of the last stop, or of a start that failed.
    stopped: std::sync::Weak<MailInstance>,
}

impl Made {
    /// The live instance, else the stopped instance if something still holds it.
    fn current(&self) -> Option<Arc<MailInstance>> {
        self.live.clone().or_else(|| self.stopped.upgrade())
    }

    /// Holds `instance` weakly from now on, when it is the live instance.
    fn demote(&mut self, instance: &Arc<MailInstance>) {
        if self.live.as_ref().is_some_and(|live| Arc::ptr_eq(live, instance)) {
            self.stopped = Arc::downgrade(instance);
            self.live = None;
        }
    }
}

impl std::fmt::Debug for Mail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mail").finish_non_exhaustive()
    }
}

impl Mail {
    /// The instance of `cx`: the one that `router` or an earlier call made for `cx`, else a new one, which later calls
    /// with `cx` get. An instance of another context (another org of a shard, a reload) is never given to this context
    /// (security T2, T8a): it is dropped with the `error` line `mail_state_mismatch`.
    ///
    /// # Errors
    /// The errors of [`MailInstance::of_context`] when a new instance cannot be made.
    pub fn state_for(&self, cx: &Arc<PackageContext>) -> Result<Arc<MailInstance>, PackageError> {
        let mut made = self.made.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(instance) = made.current() {
            if Arc::ptr_eq(&instance.cx, cx) {
                made.live = Some(Arc::clone(&instance));
                return Ok(instance);
            }
            tracing::error!(event = "mail_state_mismatch", "the start has another context than the router: it gets a new instance");
        }
        *made = Made::default();
        let instance = MailInstance::of_context(cx)?;
        made.live = Some(Arc::clone(&instance));
        Ok(instance)
    }

    /// The instance that `router` or [`Mail::state_for`] made last (feature `test-support`): a test compares it with the
    /// instance that [`Mail::state_for`] gives.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn made_instance(&self) -> Option<Arc<MailInstance>> {
        self.made.lock().unwrap_or_else(PoisonError::into_inner).current()
    }

    /// True when this `Mail` holds an instance strongly (feature `test-support`): from a router or a start until the stop.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn holds_instance(&self) -> bool {
        self.made.lock().unwrap_or_else(PoisonError::into_inner).live.is_some()
    }
}

/// The text of a placeholder listener: SMTP gets `421`, IMAP gets `* BYE` (plan ruling 4).
fn closing_text(listener: &str) -> &'static [u8] {
    if listener == "imaps" { b"* BYE not yet served\r\n" } else { b"421 4.3.2 not yet served\r\n" }
}

/// The handler of a listener whose protocol a later task builds: it writes the close text and closes the connection. It
/// reads no byte, so it takes no command and no credential, and it never starts TLS.
struct Placeholder {
    text: &'static [u8],
}

impl Handler for Placeholder {
    fn serve(&self, mut conn: Conn) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        let text = self.text;
        Box::pin(async move {
            let written = async {
                conn.write_all(text).await?;
                conn.flush().await?;
                conn.shutdown().await
            };
            if let Err(error) = written.await {
                tracing::debug!(event = "mail_placeholder_closed", kind = ?error.kind(), "a placeholder connection ended with an error");
            }
        })
    }
}

/// The limits of the listeners: the mail defaults with the caps of the settings.
fn limits_of(settings: &MailSettings) -> ListenLimits {
    let cap = |value: u64| usize::try_from(value).unwrap_or(usize::MAX);
    ListenLimits {
        max_open: cap(settings.listen_max_connections),
        max_per_peer: cap(settings.listen_max_per_address),
        ..ListenLimits::mail()
    }
}

/// The listener of inbound mail (port 25): the SMTP session of [`InboundHandler`] serves it.
const INBOUND_LISTENER: &str = "smtp";

/// The error of a listener `name` that cannot be served.
fn listener_failed(name: &str, error: &ferrobase_listen::ListenError) -> PackageError {
    PackageError { code: "mail_listener_failed", message: format!("the listener mailproto.{name} cannot be served: {error}") }
}

/// Serves the bound listener `smtp` of `instance` with [`InboundHandler`] and `limits` (spec 7.1, 12.1); `None` when it is
/// not bound. The value of `inbound` does not change it: a package with `inbound = webhook` still serves a bound `smtp`
/// (spec 13.1).
fn serve_inbound(instance: &Arc<MailInstance>, limits: ListenLimits) -> Result<Option<Listener>, PackageError> {
    let Some(bound): Option<BoundListener> = instance.context().take_bound(INBOUND_LISTENER) else { return Ok(None) };
    // The handle of the package stops the listener with `Listener::stop`; this watch never turns true.
    let (_never, stop) = tokio::sync::watch::channel(false);
    let handler = Arc::new(InboundHandler::new(Arc::clone(instance)));
    bound.serve(limits, handler, stop).map(Some).map_err(|error| listener_failed(INBOUND_LISTENER, &error))
}

/// Serves each other bound listener of `cx` with the placeholder handler. Each listener is taken, so an org of a shard can
/// open.
fn serve_placeholders(cx: &PackageContext, limits: ListenLimits) -> Result<Vec<Listener>, PackageError> {
    let mut listeners = Vec::new();
    for declared in DECL.listeners.iter().filter(|declared| declared.name != INBOUND_LISTENER) {
        let Some(bound): Option<BoundListener> = cx.take_bound(declared.name) else { continue };
        // The handle of the package stops each listener with `Listener::stop`; this watch never turns true.
        let (_never, stop) = tokio::sync::watch::channel(false);
        let handler = Arc::new(Placeholder { text: closing_text(declared.name) });
        let listener = bound.serve(limits, handler, stop).map_err(|error| listener_failed(declared.name, &error))?;
        listeners.push(listener);
    }
    Ok(listeners)
}

impl RustPackage for Mail {
    fn decl(&self) -> &'static PackageDecl {
        &DECL
    }

    /// The routes of [`http::routes`] on the instance of `cx`, which `start` gets. When the settings do not parse it makes
    /// no instance and no route: the start then gives the error.
    fn router(&self, cx: &Arc<PackageContext>) -> Router {
        let instance = MailInstance::of_context(cx);
        if let Err(error) = &instance {
            tracing::debug!(event = "mail_router_no_instance", code = error.code, "the router made no instance");
        }
        let routes = instance.as_ref().map_or_else(|_| Router::new(), |instance| http::routes(Arc::clone(instance)));
        *self.made.lock().unwrap_or_else(PoisonError::into_inner) = Made { live: instance.ok(), stopped: std::sync::Weak::new() };
        routes
    }

    /// Gets the instance of `cx` (a bad setting stops the start and names the key), serves the bound listener `smtp` with
    /// the SMTP session of inbound mail and each other bound listener with the placeholder handler, each with the caps of
    /// `listen.maxConnections` and `listen.maxPerAddress`, and starts the tasks of the instance and the extraction task.
    /// The handle stops each listener first (with the grace of 5 s for a session in DATA), then stops each task and
    /// waits for it (C-M5 of the final review: a message in DATA ends while the after-commit runner still runs).
    ///
    /// A context with no convert service stops the start (`mail_no_convert`): the text of an attachment comes only from
    /// the convert worker (ruling 21), and the server process never parses an attachment.
    /// After the stop, and after a start that fails, the `Mail` holds the instance weakly (`Made`).
    fn start(&self, cx: Arc<PackageContext>) -> PackageFuture<'static, Result<PackageHandle, PackageError>> {
        let instance = self.state_for(&cx);
        let made = Arc::clone(&self.made);
        Box::pin(async move {
            let instance = instance?;
            let started = start_instance(&instance, &made);
            if started.is_err() {
                made.lock().unwrap_or_else(PoisonError::into_inner).demote(&instance);
            }
            started
        })
    }

    /// The seed of spec 28.6 ([`seed::run`]).
    fn seed(&self, cx: SeedContext) -> Option<PackageFuture<'static, Result<(), PackageError>>> {
        Some(Box::pin(seed::run(cx)))
    }

    /// The host name of the mail server, when the setting has a value that is a DNS name (the start refuses another).
    fn tls_names(&self, settings: &BTreeMap<String, Option<serde_json::Value>>) -> Vec<String> {
        settings
            .get("hostname")
            .and_then(Option::as_ref)
            .and_then(serde_json::Value::as_str)
            .filter(|name| settings::dns_name(name).is_ok())
            .map_or_default(|name| vec![name.to_ascii_lowercase()])
    }

    fn registry_types(&self) -> Option<&'static str> {
        Some(include_str!("../mailproto-registries.d.ts"))
    }

    /// Hands over or closes the leaver's addresses and sole-owned shared mailboxes (plan offboard, D6). The ids of new
    /// rows come from the clock of the instance that the start made: a package that did not start has no step.
    fn offboard(&self, cx: &mut OffboardContext<'_, '_>) -> Result<OffboardCounts, OffboardError> {
        offboard::run(cx, &InstanceIds(self))
    }
}

/// The start of `instance` (see [`Mail::start`]); the stop of the handle makes `made` hold the instance weakly.
fn start_instance(instance: &Arc<MailInstance>, made: &Arc<Mutex<Made>>) -> Result<PackageHandle, PackageError> {
    let Some(convert) = instance.context().convert().cloned() else {
        return Err(PackageError {
            code: "mail_no_convert",
            message: "the context has no convert service: the text of attachments needs the convert worker".to_string(),
        });
    };
    let limits = limits_of(&instance.settings);
    let mut listeners: Vec<Listener> = serve_inbound(instance, limits)?.into_iter().collect();
    listeners.extend(serve_placeholders(instance.context(), limits)?);
    let mut tasks = instance.start_tasks();
    let extractor = Arc::new(ExtractAdapter::new(convert, &instance.settings));
    tasks.push(start_extract_task(instance, extractor));
    let (instance, made) = (Arc::clone(instance), Arc::clone(made));
    Ok(PackageHandle::new(move || {
        Box::pin(async move {
            // The listeners stop first: no new mail comes in after the stop of the tasks, and a session in DATA ends
            // while the after-commit runner still runs.
            let grace = instance.stop_grace();
            for listener in listeners {
                listener.stop(grace).await;
            }
            instance.stop();
            for task in tasks {
                if task.await.is_err() {
                    tracing::warn!(event = "mail_task_failed", code = "panic", "a task of the package ended with a panic");
                }
            }
            made.lock().unwrap_or_else(PoisonError::into_inner).demote(&instance);
        })
    }))
}

/// The ids of the new rows of the offboard step: of the clock of the instance that the start made. Each id reads the
/// instance, so a step that makes no row needs none.
struct InstanceIds<'a>(&'a Mail);

impl ids::RowIds for InstanceIds<'_> {
    fn new_id(&self) -> Result<String, DataError> {
        let Some(instance) = self.0.made.lock().unwrap_or_else(PoisonError::into_inner).live.clone() else {
            return Err(DataError::Storage("the package has no instance for the ids of new rows".to_string()));
        };
        ids::ClockIds::new(instance.context().clock()).new_id()
    }
}
