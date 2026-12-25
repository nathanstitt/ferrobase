//! Custom host names of the orgs (plan 9-3, rulings 9 to 14; checklist 1, 4, 5, 7, 11, 12, 19, 33).
//!
//! An org can hold up to `router.hostnames.perOrg` custom names (for example `shop.example`). A name is `pending` until
//! its DNS proof is seen, and only a `verified` name routes ([`HostTable`]). The proof names the org by its slug host
//! `<slug>.<base>`: a CNAME of the name with exactly that target, or a TXT record at `_ferrobase.<name>` with exactly
//! the text `ferrobase-verify=<slug>.<base>`. Only a definitive DNS answer changes a state: a time-out or SERVFAIL gives
//! `dns_failed` and writes nothing.
//!
//! - Each lookup has [`LOOKUP_TIME`] on the router's timer, and at most [`MAX_LOOKUPS`] run at once (one semaphore for
//!   the ops and the checks).
//! - A write after a lookup is one transaction that reads the row again ([`Store::record_hostname_check`],
//!   [`Store::move_hostname`]): a remove or a move that ran during the lookup is not undone (checklist 4).
//! - A name that another org holds moves only by the verify of the org that its DNS proof names (ruling 12), in one
//!   transaction, with an event for each org.
//! - The checks again ([`Hostnames::check_due`], on the timer): each `pending` row each [`PENDING_EVERY`], each
//!   `verified` row each [`VERIFIED_EVERY`]; [`DEMOTE_AFTER`] definitive "no" answers in a row make a `verified` row
//!   `pending` again (one `warn`, the event `hostname_lost`).
//! - Each change of the hostname rows of one org runs under the org lock (checklist 1); a move takes the lock of the org
//!   that verifies only (no lock of one org waits for another), and the transaction of the store keeps the two rows
//!   one step.
//! - After each committed change the table of the front is read again, and in ACME mode the TLS name follows the row
//!   (checklist 5): asked for when the row is `verified` and the org has a TLS name (`active` or `suspended`, not
//!   hidden), released else.
use std::{
    collections::{BTreeMap, HashMap},
    net::IpAddr,
    sync::{Arc, PoisonError, RwLock},
    time::Duration,
};

use ferrobase_sync::time::{Every, Timer, TimerError, every};
use serde_json::{Value, json};
use tokio::sync::{Semaphore, watch};

use crate::{
    admin::AdminError,
    dns::{DnsLookup, Lookup, normal_name},
    lifecycle::Lifecycle,
    settings::{RouterSettings, TlsMode},
    store::{HostCheck, NameAdd, NameRow, NameState, OrgRow, OrgStatus, Store, StoreError},
    tls::{NameLists, RouterTls, has_name, orgs_by_id, router_names},
};

/// The most DNS lookups at once (9-3 ruling 11, checklist 19).
pub const MAX_LOOKUPS: usize = 8;

/// The time of one DNS lookup (9-3 ruling 10, checklist 19).
pub const LOOKUP_TIME: Duration = Duration::from_secs(10);

/// The time between two checks of a `pending` row (9-3 ruling 11).
pub const PENDING_EVERY: Duration = Duration::from_secs(60 * 60);

/// The time between two checks of a `verified` row (9-3 ruling 11).
pub const VERIFIED_EVERY: Duration = Duration::from_secs(24 * 60 * 60);

/// The definitive "no" answers in a row that make a `verified` row `pending` again (9-3 ruling 11).
pub const DEMOTE_AFTER: u32 = 3;

/// The time between two runs of [`Hostnames::check_due`]: a row is checked at most this much after it is due.
pub const CHECK_TICK: Duration = Duration::from_secs(5 * 60);

/// The rows that one run of the checks proves at once: each proof makes two lookups.
const ROWS_AT_ONCE: usize = MAX_LOOKUPS / 2;

/// The start of the name of the TXT record of a proof.
pub const TXT_LABEL: &str = "_ferrobase.";

/// The start of the text of the TXT record of a proof.
pub const TXT_VALUE: &str = "ferrobase-verify=";

/// Why a name is refused (9-3 ruling 9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameRefusal {
    /// Not a host name of at least two labels of `[a-z0-9-]` (or an IP address, or a `*`).
    Invalid,
    /// The base domain, a name below it, or `router.mail.mxHostname`: names of the router.
    UnderBase,
}

/// The normal form of the custom host name `raw` (lower case, one last dot removed), when it passes the rules of 9-3
/// ruling 9 for the base domain `base` and the MX host `mx`.
///
/// # Errors
/// A [`NameRefusal`].
pub fn check_name(raw: &str, base: &str, mx: Option<&str>) -> Result<String, NameRefusal> {
    let name = normal_name(raw);
    // Two labels or more; [`is_dns_name`] has the rule of each label and of the length (`normal_name` gave lower case).
    if !name.contains('.') || !ferrobase_shard_protocol::is_dns_name(&name) || name.parse::<IpAddr>().is_ok() {
        return Err(NameRefusal::Invalid);
    }
    let base = normal_name(base);
    if name == base || name.ends_with(&format!(".{base}")) || mx.is_some_and(|mx| normal_name(mx) == name) {
        return Err(NameRefusal::UnderBase);
    }
    Ok(name)
}

/// One verified name of the [`HostTable`].
#[derive(Debug, Clone)]
struct HostEntry {
    /// The slug of its org.
    slug: String,
    /// True when its org has a TLS name ([`has_name`]: `active` or `suspended`, not hidden, not purged).
    named: bool,
}

/// The live map of the front (checklist 7): each `verified` custom name to the slug of its org. A `pending` name is not
/// in it. A clone shares it.
#[derive(Debug, Clone, Default)]
pub struct HostTable(Arc<RwLock<HashMap<String, HostEntry>>>);

impl HostTable {
    /// The slug of the org of the verified name `host` (a normal host), or `None`. The front then asks the lifecycle,
    /// which gives the one 404 to an org that is not routable (hidden, archived, purging).
    #[must_use]
    pub fn slug_of(&self, host: &str) -> Option<String> {
        self.0.read().unwrap_or_else(PoisonError::into_inner).get(host).map(|entry| entry.slug.clone())
    }

    /// True when `host` (a normal host) is a verified name of an org with a TLS name: the port-80 router redirects it
    /// (fix round 2 F1). A name of a hidden, archived or purging org gets the 421 of an unknown name.
    #[must_use]
    pub fn redirects(&self, host: &str) -> bool {
        self.0.read().unwrap_or_else(PoisonError::into_inner).get(host).is_some_and(|entry| entry.named)
    }

    /// Each name of the table, with its slug.
    #[must_use]
    pub fn entries(&self) -> BTreeMap<String, String> {
        let map = self.0.read().unwrap_or_else(PoisonError::into_inner);
        map.iter().map(|(name, entry)| (name.clone(), entry.slug.clone())).collect()
    }

    fn replace(&self, map: HashMap<String, HostEntry>) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = map;
    }
}

/// The answer of a DNS proof (of a host name or of a mail domain).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Proof {
    /// The CNAME or the TXT record names the org.
    Proved,
    /// Both answers are definitive, and neither names the org.
    NotProved,
    /// No proof, and an answer is not definitive: no state changes.
    Failed,
}

/// A row that a `Claim` added (9-3 ruling 14): the poll of the events checks its DNS proof at once.
#[derive(Debug, Clone)]
pub(crate) struct ClaimCheck {
    /// The new `pending` row.
    pub(crate) row: NameRow,
    /// Its org.
    pub(crate) org: OrgRow,
}

/// The org `slug` that sends a `Claim` (9-3 ruling 14), read under its org lock: it must have a name (`active` or
/// `suspended`, not hidden, not purged); a hidden, archived or purging org is `bad_status`.
pub(crate) async fn claimer(store: &Store, slug: &str) -> Result<OrgRow, &'static str> {
    match store.org_by_slug(slug).await {
        Ok(Some(org)) if has_name(&org) => Ok(org),
        Ok(_) => Err("bad_status"),
        Err(error) => Err(error.code()),
    }
}

/// What [`Hostnames`] shares.
struct Inner {
    store: Store,
    settings: Arc<RouterSettings>,
    dns: Arc<dyn DnsLookup>,
    timer: Arc<dyn Timer>,
    lifecycle: Lifecycle,
    tls: Option<Arc<RouterTls>>,
    lookups: Arc<Semaphore>,
    table: HostTable,
    /// One reload of the table and of the TLS names at a time: the last one reads the last commit.
    refresh: tokio::sync::Mutex<()>,
    /// The count of runs of [`Hostnames::check_due`] that ended.
    rounds: watch::Sender<u64>,
    /// The count of refreshes that asked for the lock of the refresh (for the tests).
    #[cfg(feature = "test-support")]
    refreshes: watch::Sender<u64>,
}

/// The custom host names of the router. A clone shares them.
#[derive(Clone)]
pub struct Hostnames {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Hostnames {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hostnames").finish_non_exhaustive()
    }
}

/// The admin error of a refused name.
fn refusal(refused: NameRefusal) -> AdminError {
    match refused {
        NameRefusal::Invalid => AdminError::new(
            "invalid_hostname",
            400,
            "a host name is 2 or more labels of a-z, 0-9 and -, at most 253 bytes, not an IP address",
        ),
        NameRefusal::UnderBase => {
            AdminError::new("under_base", 400, "the name is the base domain, a name below it, or the MX host of the router")
        }
    }
}

/// The admin error of a failure of the store in a hostname op.
fn store_error(error: StoreError) -> AdminError {
    match error {
        StoreError::Taken => AdminError::new("hostname_taken", 409, "another org holds this name"),
        StoreError::TooMany { limit } => {
            AdminError::new("limit", 409, format!("the org holds {limit} host names, the most that router.hostnames.perOrg permits"))
        }
        StoreError::UnknownName => AdminError::new("unknown_name", 404, "the org holds no such host name"),
        StoreError::NotVerified => not_verified(),
        other => other.into(),
    }
}

/// The error of a primary name that is not verified.
fn not_verified() -> AdminError {
    AdminError::new("not_verified", 409, "only a verified host name can be the primary name")
}

/// The error of a proof with no definitive answer.
fn dns_failed() -> AdminError {
    AdminError::new("dns_failed", 503, "the DNS gave no definitive answer; the state did not change; try again later")
}

impl Hostnames {
    /// The host names of the router over `store`, with the DNS `dns`, the timer `timer`, the org locks of `lifecycle`
    /// and the TLS names of `tls`. It removes the rows of each org that is `purging` or purged (a purge that a stop
    /// cut), then reads the table of the front from the store.
    ///
    /// # Errors
    /// A failure of the store.
    pub async fn start(
        store: Store,
        settings: Arc<RouterSettings>,
        dns: Arc<dyn DnsLookup>,
        timer: Arc<dyn Timer>,
        lifecycle: Lifecycle,
        tls: Option<Arc<RouterTls>>,
    ) -> Result<Hostnames, StoreError> {
        let inner = Inner {
            store,
            settings,
            dns,
            timer,
            lifecycle,
            tls,
            lookups: Arc::new(Semaphore::new(MAX_LOOKUPS)),
            table: HostTable::default(),
            refresh: tokio::sync::Mutex::new(()),
            rounds: watch::Sender::new(0),
            #[cfg(feature = "test-support")]
            refreshes: watch::Sender::new(0),
        };
        let hostnames = Hostnames { inner: Arc::new(inner) };
        // A purge that a stop cut frees the names of its org here (the start of the TLS service released their
        // certificates already: such an org has no TLS name).
        for org in hostnames.inner.store.orgs().await? {
            if org.purged || org.status == OrgStatus::Purging {
                let removed = hostnames.inner.store.remove_hostnames_of(&org.id).await?;
                if !removed.is_empty() {
                    tracing::warn!(org = %org.slug, names = removed.len(), "the purge of this org was cut; its host names are removed now");
                }
            }
        }
        hostnames.reload_table().await?;
        Ok(hostnames)
    }

    /// The table of the front.
    #[must_use]
    pub fn table(&self) -> HostTable {
        self.inner.table.clone()
    }

    /// The lookups that can start now (a test reads it while lookups wait).
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn free_lookups(&self) -> usize {
        self.inner.lookups.available_permits()
    }

    /// The count of runs of [`Hostnames::check_due`] that ended.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn round_count(&self) -> u64 {
        *self.inner.rounds.borrow()
    }

    /// Ends when at least `n` runs of [`Hostnames::check_due`] ended.
    #[cfg(feature = "test-support")]
    pub async fn rounds(&self, n: u64) {
        let mut rounds = self.inner.rounds.subscribe();
        // The sender lives in `self`.
        let _ = rounds.wait_for(|count| *count >= n).await;
    }

    /// Holds the lock of the refresh until the drop of the answer: no refresh ends before it. The lock is fair.
    #[cfg(feature = "test-support")]
    pub async fn hold_refresh(&self) -> impl Drop + '_ {
        self.inner.refresh.lock().await
    }

    /// The count of refreshes after a change that asked for the lock of the refresh.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn refresh_count(&self) -> u64 {
        *self.inner.refreshes.borrow()
    }

    /// Ends when at least `n` refreshes after a change asked for the lock of the refresh.
    #[cfg(feature = "test-support")]
    pub async fn refreshes_entered(&self, n: u64) {
        let mut refreshes = self.inner.refreshes.subscribe();
        // The sender lives in `self`.
        let _ = refreshes.wait_for(|count| *count >= n).await;
    }

    /// The slug host of `slug`: the name that its proof names.
    fn target(&self, slug: &str) -> String {
        format!("{slug}.{}", self.inner.settings.base_domain)
    }

    /// The records of the proof of `name` for the org `slug`.
    fn records(&self, slug: &str, name: &str) -> Value {
        let target = self.target(slug);
        json!({
            "cname": { "name": name, "target": target },
            "txt": { "name": format!("{TXT_LABEL}{name}"), "value": format!("{TXT_VALUE}{target}") },
        })
    }

    /// The view of `row` of the org `slug` in an answer.
    fn view(&self, slug: &str, row: &NameRow) -> Value {
        json!({
            "name": row.name,
            "state": row.state.as_str(),
            "primary": row.primary,
            "addedAt": row.added_at,
            "checkedAt": row.checked_at,
            "verifiedAt": row.verified_at,
            "fails": row.fails,
            "records": self.records(slug, &row.name),
        })
    }

    /// The normal form of `raw` for an op, and the check that names can be served (9-3 ruling 3: the files mode with TLS
    /// in the front has only the pair of the base domain, which cannot cover a custom name).
    fn name_for_op(&self, raw: &str) -> Result<String, AdminError> {
        let settings = &self.inner.settings;
        if settings.http_tls && matches!(settings.tls.mode, TlsMode::Files { .. }) {
            return Err(AdminError::new(
                "not_configured",
                409,
                "router.tls.mode = files serves only the names of its pair: custom host names need acme, or a proxy in front",
            ));
        }
        check_name(raw, &settings.base_domain, settings.mail.mx_hostname.as_deref()).map_err(refusal)
    }

    /// `org hostname add` (9-3 rulings 9 and 14): a new `pending` row of the org `org`. The answer gives the records of
    /// the proof. The caller holds the admin lock of the slug.
    ///
    /// # Errors
    /// `not_configured`, `invalid_hostname`, `under_base`, `hostname_taken`, `limit`, or a code of the store.
    pub async fn add(&self, org: &OrgRow, raw: &str) -> Result<Value, AdminError> {
        let name = self.name_for_op(raw)?;
        let now = self.inner.timer.now_ms();
        let added = {
            let _org = self.inner.lifecycle.hold(&org.slug).await;
            self.inner.store.add_hostname(&org.id, &name, now, self.inner.settings.hostnames.per_org).await.map_err(store_error)?
        };
        let detail = json!({ "name": name }).to_string();
        if let NameAdd::Replaced { from } = &added {
            self.event(from, "hostname_replaced", now, &detail).await;
        }
        if added != NameAdd::Held {
            self.event(&org.id, "hostname_added", now, &detail).await;
        }
        self.refresh(&name).await;
        let row = self.inner.store.hostname(&name).await?.ok_or(StoreError::UnknownName).map_err(store_error)?;
        Ok(json!({ "hostname": self.view(&org.slug, &row) }))
    }

    /// `org hostname verify` (9-3 rulings 10 and 12): checks the DNS proof of `raw` for the org `org` now. A row of the
    /// org becomes `verified` with a proof (a "no" counts as a check of ruling 11); a row of another org moves to the org
    /// only with a proof. The caller holds the admin lock of the slug.
    ///
    /// # Errors
    /// `dns_failed` (nothing is written), `unknown_name` (also when the row was removed during the lookup),
    /// `hostname_taken` (another org holds the name, and the proof does not name this org), `limit`, or a code of the
    /// store.
    pub async fn verify(&self, org: &OrgRow, raw: &str) -> Result<Value, AdminError> {
        let name = self.name_for_op(raw)?;
        let row = self.inner.store.hostname(&name).await?.ok_or(StoreError::UnknownName).map_err(store_error)?;
        let proof = self.prove(&name, &org.slug).await;
        let now = self.inner.timer.now_ms();
        match proof {
            Proof::Failed => return Err(dns_failed()),
            Proof::NotProved if row.org != org.id => {
                return Err(AdminError::new(
                    "hostname_taken",
                    409,
                    "another org holds this name, and its DNS proof does not name this org",
                ));
            }
            _ => {}
        }
        let proved = proof == Proof::Proved;
        if row.org == org.id {
            let checked = {
                let _org = self.inner.lifecycle.hold(&org.slug).await;
                self.inner.store.record_hostname_check(&name, &org.id, proved, now, DEMOTE_AFTER).await?
            };
            match checked {
                HostCheck::Gone => return Err(store_error(StoreError::UnknownName)),
                HostCheck::Demoted => {
                    tracing::warn!(org = %org.slug, name = %name, event = "hostname_lost", "the DNS proof of a host name is gone three checks in a row; the name is pending again");
                }
                _ => {}
            }
        } else {
            let _org = self.inner.lifecycle.hold(&org.slug).await;
            let limit = self.inner.settings.hostnames.per_org;
            self.inner.store.move_hostname(&name, &row.org, &org.id, now, limit).await.map_err(store_error)?;
            tracing::info!(org = %org.slug, name = %name, "a host name moved to the org that its DNS proof names");
        }
        self.refresh(&name).await;
        let row = self.inner.store.hostname(&name).await?.filter(|row| row.org == org.id);
        let row = row.ok_or(StoreError::UnknownName).map_err(store_error)?;
        Ok(json!({ "hostname": self.view(&org.slug, &row), "proved": proved }))
    }

    /// `org hostname remove` (9-3 ruling 14): removes the row `raw` of the org `org`; its certificate goes after the row.
    ///
    /// # Errors
    /// `unknown_name`, or a code of the store.
    pub async fn remove(&self, org: &OrgRow, raw: &str) -> Result<Value, AdminError> {
        let name = normal_name(raw);
        {
            let _org = self.inner.lifecycle.hold(&org.slug).await;
            self.inner.store.remove_hostname(&name, &org.id).await.map_err(store_error)?;
        }
        self.event(&org.id, "hostname_removed", self.inner.timer.now_ms(), &json!({ "name": name }).to_string()).await;
        self.refresh(&name).await;
        Ok(json!({ "removed": name }))
    }

    /// `org hostname primary` (9-3 ruling 13): makes the `verified` row `raw` the primary name of the org `org`, or
    /// clears the primary for `None`. It applies at the next open of the org.
    ///
    /// # Errors
    /// `unknown_name`, `not_verified`, or a code of the store.
    pub async fn primary(&self, org: &OrgRow, raw: Option<&str>) -> Result<Value, AdminError> {
        let name = raw.map(normal_name);
        {
            // Each change of the state of a row of the org holds this lock (a move away deletes the row, and the store
            // then refuses the name), so the row is still verified at the write.
            let _org = self.inner.lifecycle.hold(&org.slug).await;
            if let Some(name) = &name {
                let row = self.inner.store.hostname(name).await?.filter(|row| row.org == org.id);
                let row = row.ok_or(StoreError::UnknownName).map_err(store_error)?;
                if row.state != NameState::Verified {
                    return Err(not_verified());
                }
            }
            self.inner.store.set_primary(&org.id, name.as_deref()).await.map_err(store_error)?;
        }
        self.event(&org.id, "hostname_primary", self.inner.timer.now_ms(), &json!({ "name": name }).to_string()).await;
        Ok(json!({
            "primary": name,
            "note": "the public URL and the reset link use the primary name from the next open of the org (org plan <slug> <plan> --now opens it again now)",
        }))
    }

    /// A `Claim` of the kind `hostname` of the org `slug` (9-3 ruling 14; checklist 10): a new `pending` row when the
    /// name rules and the limit pass. It never verifies a row and never takes a row of another org (also a `pending`
    /// one of 7 days or more is replaced only as an add does). Gives the row to check at once, or `None` when the org
    /// holds the row already (no change).
    ///
    /// # Errors
    /// The code of the refusal: `not_configured`, `invalid_hostname`, `under_base`, `bad_status`, `hostname_taken`,
    /// `limit`, or a code of the store.
    pub(crate) async fn claim(&self, slug: &str, raw: &str) -> Result<Option<ClaimCheck>, &'static str> {
        let name = self.name_for_op(raw).map_err(|error| error.code)?;
        let now = self.inner.timer.now_ms();
        let (org, added) = {
            let _org = self.inner.lifecycle.hold(slug).await;
            let org = claimer(&self.inner.store, slug).await?;
            let limit = self.inner.settings.hostnames.per_org;
            let added = self.inner.store.add_hostname(&org.id, &name, now, limit).await.map_err(|error| store_error(error).code)?;
            (org, added)
        };
        if added == NameAdd::Held {
            return Ok(None);
        }
        let detail = json!({ "name": name }).to_string();
        if let NameAdd::Replaced { from } = &added {
            self.event(from, "hostname_replaced", now, &detail).await;
        }
        self.event(&org.id, "hostname_added", now, &detail).await;
        self.refresh(&name).await;
        let row = self.inner.store.hostname(&name).await.map_err(|error| error.code())?.filter(|row| row.org == org.id);
        Ok(row.map(|row| ClaimCheck { row, org }))
    }

    /// The check at once of a row that a claim added: as a check again (one transaction that reads the row again).
    pub(crate) async fn check_claimed(&self, check: ClaimCheck) {
        self.check_one(&check.row, &check.org).await;
    }

    /// A `Release` of the kind `hostname` of the org `slug` (9-3 ruling 14; checklist 10): removes the row only when the
    /// org holds it. True when a row was removed.
    ///
    /// # Errors
    /// A failure of the store.
    pub(crate) async fn release_claim(&self, slug: &str, raw: &str) -> Result<bool, StoreError> {
        let name = normal_name(raw);
        let org = {
            let _org = self.inner.lifecycle.hold(slug).await;
            let Some(org) = self.inner.store.org_by_slug(slug).await? else { return Ok(false) };
            match self.inner.store.remove_hostname(&name, &org.id).await {
                Ok(()) => org,
                Err(StoreError::UnknownName) => return Ok(false),
                Err(error) => return Err(error),
            }
        };
        self.event(&org.id, "hostname_removed", self.inner.timer.now_ms(), &json!({ "name": name }).to_string()).await;
        self.refresh(&name).await;
        Ok(true)
    }

    /// `org hostname list`: each host name of the org `org`, with the records of its proof.
    ///
    /// # Errors
    /// A code of the store.
    pub async fn list(&self, org: &OrgRow) -> Result<Value, AdminError> {
        let rows = self.inner.store.hostnames_of(&org.id).await?;
        let rows: Vec<Value> = rows.iter().map(|row| self.view(&org.slug, row)).collect();
        Ok(json!({ "hostnames": rows }))
    }

    /// After a change of the status or of the flag `hidden` of `org`: the purge frees its names; each other change makes
    /// the table and the TLS names of its names follow the org (a hidden org keeps its rows, gets the one 404, and has
    /// no certificate).
    ///
    /// # Errors
    /// The failure of the store when the rows of a purged org cannot be removed.
    pub async fn org_changed(&self, org: &OrgRow) -> Result<(), StoreError> {
        let names = if org.purged || org.status == OrgStatus::Purging {
            // A failure stops the purge: the org stays `purging`, and a second purge removes the rows (as the release
            // of the TLS name does).
            let _org = self.inner.lifecycle.hold(&org.slug).await;
            Ok(self.inner.store.remove_hostnames_of(&org.id).await?)
        } else {
            let rows = self.inner.store.hostnames_of(&org.id).await;
            rows.map(|rows| rows.into_iter().map(|row| row.name).collect()).map_err(|error| {
                tracing::error!(org = %org.slug, error = %error, "the host names of the org cannot be read; their TLS names did not change");
            })
        };
        let Ok(names) = names else { return Ok(()) };
        self.refresh_all(&names).await;
        Ok(())
    }

    /// One run of the checks again (9-3 ruling 11): each row whose time came is proved again, `ROWS_AT_ONCE` at a
    /// time. Gives the count of rows that it checked.
    pub async fn check_due(&self) -> usize {
        // Each run reads the table again, so a refresh that failed leaves no stale table for long.
        if let Err(error) = self.reload_table().await {
            tracing::error!(error = %error, "the store cannot read the host names; the table of the front did not change");
        }
        let checked = self.check_due_rows().await;
        self.inner.rounds.send_modify(|count| *count += 1);
        checked
    }

    async fn check_due_rows(&self) -> usize {
        let (rows, orgs) = match (self.inner.store.hostnames().await, self.inner.store.orgs().await) {
            (Ok(rows), Ok(orgs)) => (rows, orgs),
            (Err(error), _) | (_, Err(error)) => {
                tracing::error!(error = %error, "the store cannot read the host names; no check runs now");
                return 0;
            }
        };
        let orgs: HashMap<String, OrgRow> = orgs.into_iter().map(|org| (org.id.clone(), org)).collect();
        let now = self.inner.timer.now_ms();
        let due: Vec<(NameRow, OrgRow)> = rows
            .into_iter()
            .filter(|row| {
                let every = if row.state == NameState::Pending { PENDING_EVERY } else { VERIFIED_EVERY };
                let last = row.checked_at.unwrap_or(row.added_at);
                now.saturating_sub(last) >= i64::try_from(every.as_millis()).unwrap_or(i64::MAX)
            })
            .filter_map(|row| orgs.get(&row.org).filter(|org| !org.purged).cloned().map(|org| (row, org)))
            .collect();
        let count = due.len();
        let mut running = std::collections::VecDeque::new();
        for (row, org) in due {
            if running.len() >= ROWS_AT_ONCE
                && let Some(first) = running.pop_front()
            {
                let _ = first.await;
            }
            let hostnames = self.clone();
            running.push_back(ferrobase_spawn::spawn(async move { hostnames.check_one(&row, &org).await }));
        }
        for task in running {
            let _ = task.await;
        }
        count
    }

    /// The check again of `row` of `org`: a definitive answer is written in one transaction that reads the row again.
    async fn check_one(&self, row: &NameRow, org: &OrgRow) {
        let proof = self.prove(&row.name, &org.slug).await;
        if proof == Proof::Failed {
            tracing::info!(org = %org.slug, name = %row.name, code = "dns_failed", "the DNS gave no definitive answer for a host name; its state stays");
            return;
        }
        let now = self.inner.timer.now_ms();
        let checked = {
            let _org = self.inner.lifecycle.hold(&org.slug).await;
            self.inner.store.record_hostname_check(&row.name, &org.id, proof == Proof::Proved, now, DEMOTE_AFTER).await
        };
        match checked {
            Ok(HostCheck::Demoted) => {
                tracing::warn!(org = %org.slug, name = %row.name, event = "hostname_lost", "the DNS proof of a host name is gone three checks in a row; the name is pending again");
                self.refresh(&row.name).await;
            }
            Ok(HostCheck::Verified { newly: true }) => self.refresh(&row.name).await,
            Ok(_) => {}
            Err(error) => tracing::error!(org = %org.slug, name = %row.name, error = %error, "the check of a host name cannot be written"),
        }
    }

    /// Runs [`Hostnames::check_due`] each [`CHECK_TICK`] on the timer, until the drop of the returned [`Every`].
    ///
    /// # Errors
    /// None in practice: the period is not 0.
    pub fn start_checks(&self) -> Result<Every, TimerError> {
        let hostnames = self.clone();
        every("hostname checks", Arc::clone(&self.inner.timer), CHECK_TICK, move || {
            let hostnames = hostnames.clone();
            Box::pin(async move {
                hostnames.check_due().await;
            })
        })
    }

    /// The DNS proof of `name` for the org `slug`: the CNAME and the TXT lookups run at once.
    async fn prove(&self, name: &str, slug: &str) -> Proof {
        let target = self.target(slug);
        let txt_name = format!("{TXT_LABEL}{name}");
        let (cname, txt) = tokio::join!(self.lookup(|dns| dns.cname(name)), self.lookup(|dns| dns.txt(&txt_name)));
        let expected_txt = format!("{TXT_VALUE}{target}");
        let cname_proves = matches!(&cname, Lookup::Records(targets) if targets.iter().any(|found| normal_name(found) == target));
        let txt_proves = matches!(&txt, Lookup::Records(texts) if texts.contains(&expected_txt));
        if cname_proves || txt_proves {
            Proof::Proved
        } else if cname == Lookup::Failed || txt == Lookup::Failed {
            Proof::Failed
        } else {
            Proof::NotProved
        }
    }

    /// One lookup: it waits for one of the [`MAX_LOOKUPS`] places, then has [`LOOKUP_TIME`] on the timer. The mail
    /// domains use it too, so the host names and the mail domains share the places.
    pub(crate) async fn lookup<'a>(&'a self, ask: impl FnOnce(&'a dyn DnsLookup) -> crate::dns::DnsFuture<'a>) -> Lookup<Vec<String>> {
        // The semaphore is never closed.
        let Ok(_place) = self.inner.lookups.acquire().await else { return Lookup::Failed };
        let limit = self.inner.timer.sleep(LOOKUP_TIME);
        tokio::select! {
            answer = ask(&*self.inner.dns) => answer,
            () = limit => Lookup::Failed,
        }
    }

    /// Writes the event `kind` of the org `org`; a failure has one `error` line (the change is made).
    async fn event(&self, org: &str, kind: &str, at: i64, detail: &str) {
        if let Err(error) = self.inner.store.add_event(org, kind, at, Some(detail)).await {
            tracing::error!(kind, error = %error, "the event of a host name cannot be written");
        }
    }

    /// After a committed change of `name`: the table of the front, then its TLS name (ACME mode), from the store.
    async fn refresh(&self, name: &str) {
        self.refresh_all(&[name.to_owned()]).await;
    }

    /// [`Hostnames::refresh`] for each name of `names`, with one read of each list of the store.
    async fn refresh_all(&self, names: &[String]) {
        if names.is_empty() {
            return;
        }
        #[cfg(feature = "test-support")]
        self.inner.refreshes.send_modify(|count| *count += 1);
        let _one = self.inner.refresh.lock().await;
        let (orgs, hostnames) = match self.reload_table_locked().await {
            Ok(lists) => lists,
            Err(error) => {
                tracing::error!(error = %error, "the store cannot read the host names; the table of the front and their TLS names did not change");
                return;
            }
        };
        let Some(tls) = self.inner.tls.as_ref().filter(|tls| tls.is_acme()) else { return };
        let mail_domains = match self.inner.store.mail_domains().await {
            Ok(rows) => rows,
            Err(error) => {
                tracing::error!(error = %error, "the store cannot read the names of the router; the TLS name did not change");
                return;
            }
        };
        // The rule of the start (fix round 2 F4): a name that the router still wants for another reason (for example the
        // MX host) is not released.
        let router = router_names(&self.inner.settings, &NameLists { orgs, hostnames, mail_domains });
        for name in names {
            let wanted = router.wanted.contains(name);
            let done = if wanted {
                tls.request(name).await
            } else if router.releases(name) {
                tls.release(name).await
            } else {
                Ok(())
            };
            if let Err(error) = done {
                tracing::error!(name, wanted, code = error.code(), "the TLS name of a host name did not change");
            }
        }
    }

    async fn reload_table(&self) -> Result<(), StoreError> {
        let _one = self.inner.refresh.lock().await;
        self.reload_table_locked().await.map(drop)
    }

    /// Reads the table of the front from the store, and gives the lists that it read; the caller holds the lock of the
    /// refresh.
    async fn reload_table_locked(&self) -> Result<(HashMap<String, OrgRow>, Vec<NameRow>), StoreError> {
        let orgs = orgs_by_id(&self.inner.store).await?;
        let rows = self.inner.store.hostnames().await?;
        let map = rows
            .iter()
            .filter(|row| row.state == NameState::Verified)
            .filter_map(|row| {
                let org = orgs.get(&row.org)?;
                Some((row.name.clone(), HostEntry { slug: org.slug.clone(), named: has_name(org) }))
            })
            .collect();
        self.inner.table.replace(map);
        Ok((orgs, rows))
    }
}

/// The names that the TLS service must hold for the custom host names `rows` (ACME mode): each `verified` name of an
/// org of `orgs` with a TLS name.
pub(crate) fn tls_names<'a>(orgs: &'a HashMap<String, OrgRow>, rows: &'a [NameRow]) -> impl Iterator<Item = String> + 'a {
    rows.iter().filter(|row| row.state == NameState::Verified && orgs.get(&row.org).is_some_and(has_name)).map(|row| row.name.clone())
}
