//! Mail domains of the orgs (plan 9-3, rulings 9, 11, 12, 14 and 16; checklist 1, 4, 5, 8, 11, 12, 19, 33).
//!
//! An org can hold up to `router.mail.domainsPerOrg` mail domains (for example `shop.example`). A domain is `pending`
//! until both proofs are seen (Q4), and only a `verified` domain routes MX mail ([`MailDomains::org_of`]):
//!
//! - an MX record of the domain whose exchange is `router.mail.mxHostname`, and
//! - a TXT record at `_ferrobase.<domain>` with exactly the text `ferrobase-verify=<slug>.<base>`.
//!
//! The MX record alone does not prove the domain: without the TXT record the first org that claims a domain whose MX
//! points at the router would get its mail. A domain has the name rules of a custom host name (ruling 9,
//! [`check_name`]): the base domain, a name below it and the MX host are `under_base`.
//!
//! The rest is the rule of the custom host names (`hostnames.rs`), with the same code paths where they can be shared:
//!
//! - Only a definitive DNS answer changes a state. When either lookup is not definitive (a time-out or SERVFAIL), the
//!   check gives `dns_failed` and writes nothing, also when the other answer is a definitive "no".
//! - The lookups take the places of `Hostnames::lookup`: at most 8 at once for the names and the domains together,
//!   each with 10 s on the router's timer.
//! - A write after a lookup is one transaction that reads the row again by domain and org (checklist 4).
//! - A domain that another org holds moves only by the verify of the org that its proof names (ruling 12).
//! - The checks again: each `pending` row each hour, each `verified` row each 24 hours; three definitive "no" answers
//!   in a row make a `verified` row `pending` again (one `warn`, the event `mail_domain_lost`).
//! - Each change of the rows of one org runs under its org lock. The purge of an org removes its rows under the org
//!   lock, before `on_purge`; a failure stops the purge. A start removes the rows of a purge that a stop cut.
//! - The table of the MX route holds the verified domains of each org with a name (`active` or `suspended`, not
//!   hidden, not purged): a hidden, archived or purging org gets no mail.
//! - In ACME mode a verified domain of an org with a name has the TLS name `mail.<domain>` (rulings 4 and 18).
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, PoisonError, RwLock},
    time::Duration,
};

use ferrobase_sync::time::{Every, Timer, TimerError, every};
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::{
    admin::AdminError,
    dns::{Lookup, normal_name},
    hostnames::{
        CHECK_TICK, ClaimCheck, DEMOTE_AFTER, Hostnames, NameRefusal, PENDING_EVERY, Proof, TXT_LABEL, TXT_VALUE, VERIFIED_EVERY,
        check_name, claimer,
    },
    lifecycle::Lifecycle,
    settings::RouterSettings,
    store::{HostCheck, NameAdd, NameRow, NameState, OrgRow, OrgStatus, Store, StoreError},
    tls::{NameLists, RouterTls, has_name, orgs_by_id, router_names},
};

/// The first label of the mail host of a domain: its TLS name is `mail.<domain>` (9-3 ruling 18).
pub const MAIL_HOST_LABEL: &str = "mail.";

/// The rows that one run of the checks proves at once: each proof makes two lookups.
const ROWS_AT_ONCE: usize = crate::hostnames::MAX_LOOKUPS / 2;

/// The route of a recipient domain of the MX front (ruling 22 and the ruling of the coordinator on suspended orgs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MxRoute {
    /// The domain of an `active` org: the slug.
    Active(String),
    /// The domain of a `suspended` org: the recipient gets a temporary `451`.
    Suspended(String),
}

/// One domain of the [`DomainTable`]: the slug of its org, and true when the org is `suspended` (read at the reload of
/// the table, which each change of the status of an org runs).
#[derive(Debug, Clone, PartialEq, Eq)]
struct TableEntry {
    slug: String,
    suspended: bool,
}

/// The live map of the MX route (checklist 8): each `verified` mail domain of an org with a name to the slug of its
/// org. A clone shares it.
#[derive(Debug, Clone, Default)]
pub struct DomainTable(Arc<RwLock<HashMap<String, TableEntry>>>);

impl DomainTable {
    /// The slug of the org of the verified domain `domain` (any case, a last dot), or `None`.
    #[must_use]
    pub fn org_of(&self, domain: &str) -> Option<String> {
        self.entry(domain).map(|entry| entry.slug)
    }

    /// The route of the recipient domain `domain` of the MX front (any case, a last dot): the rule of
    /// [`DomainTable::org_of`], and the status of the org. `None` for a pending or unknown domain and for a domain of a
    /// hidden, archived, purging or purged org (one `550` for each).
    #[must_use]
    pub fn mx_route(&self, domain: &str) -> Option<MxRoute> {
        self.entry(domain).map(|entry| if entry.suspended { MxRoute::Suspended(entry.slug) } else { MxRoute::Active(entry.slug) })
    }

    fn entry(&self, domain: &str) -> Option<TableEntry> {
        self.0.read().unwrap_or_else(PoisonError::into_inner).get(&normal_name(domain)).cloned()
    }

    /// Each domain of the table, with its slug.
    #[must_use]
    pub fn entries(&self) -> BTreeMap<String, String> {
        self.0.read().unwrap_or_else(PoisonError::into_inner).iter().map(|(name, entry)| (name.clone(), entry.slug.clone())).collect()
    }

    fn replace(&self, map: HashMap<String, TableEntry>) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = map;
    }
}

/// What [`MailDomains`] shares.
struct Inner {
    store: Store,
    settings: Arc<RouterSettings>,
    timer: Arc<dyn Timer>,
    lifecycle: Lifecycle,
    tls: Option<Arc<RouterTls>>,
    /// The DNS and the places of its lookups, shared with the host names.
    hostnames: Hostnames,
    table: DomainTable,
    /// One reload of the table and of the TLS names at a time: the last one reads the last commit.
    refresh: tokio::sync::Mutex<()>,
    /// The count of runs of [`MailDomains::check_due`] that ended.
    rounds: watch::Sender<u64>,
}

/// The mail domains of the router. A clone shares them.
#[derive(Clone)]
pub struct MailDomains {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for MailDomains {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MailDomains").finish_non_exhaustive()
    }
}

/// The admin error of a refused domain.
fn refusal(refused: NameRefusal) -> AdminError {
    match refused {
        NameRefusal::Invalid => AdminError::new(
            "invalid_domain",
            400,
            "a mail domain is 2 or more labels of a-z, 0-9 and -, at most 253 bytes, not an IP address",
        ),
        NameRefusal::UnderBase => {
            AdminError::new("under_base", 400, "the domain is the base domain, a name below it, or the MX host of the router")
        }
    }
}

/// The admin error of a failure of the store in a domain op.
fn store_error(error: StoreError) -> AdminError {
    match error {
        StoreError::Taken => AdminError::new("domain_taken", 409, "another org holds this mail domain"),
        StoreError::TooMany { limit } => {
            AdminError::new("limit", 409, format!("the org holds {limit} mail domains, the most that router.mail.domainsPerOrg permits"))
        }
        StoreError::UnknownName => AdminError::new("unknown_domain", 404, "the org holds no such mail domain"),
        other => other.into(),
    }
}

/// The error of a proof with no definitive answer.
fn dns_failed() -> AdminError {
    AdminError::new("dns_failed", 503, "the DNS gave no definitive answer; the state did not change; try again later")
}

/// The error of an op with no `router.mail.mxHostname`: no MX record can name the router.
fn no_mx_host() -> AdminError {
    AdminError::new("not_configured", 409, "router.mail.mxHostname is not set: no MX record can name this router")
}

/// The time of `every` in milliseconds.
fn millis(every: Duration) -> i64 {
    i64::try_from(every.as_millis()).unwrap_or(i64::MAX)
}

impl MailDomains {
    /// The mail domains of the router over `store`, with the DNS and the places of the lookups of `hostnames`, the
    /// timer `timer`, the org locks of `lifecycle` and the TLS names of `tls`. It removes the rows of each org that is
    /// `purging` or purged (a purge that a stop cut), then reads the table of the MX route from the store.
    ///
    /// # Errors
    /// A failure of the store.
    pub async fn start(
        store: Store,
        settings: Arc<RouterSettings>,
        timer: Arc<dyn Timer>,
        lifecycle: Lifecycle,
        tls: Option<Arc<RouterTls>>,
        hostnames: Hostnames,
    ) -> Result<MailDomains, StoreError> {
        let inner = Inner {
            store,
            settings,
            timer,
            lifecycle,
            tls,
            hostnames,
            table: DomainTable::default(),
            refresh: tokio::sync::Mutex::new(()),
            rounds: watch::Sender::new(0),
        };
        let domains = MailDomains { inner: Arc::new(inner) };
        for org in domains.inner.store.orgs().await? {
            if org.purged || org.status == OrgStatus::Purging {
                let removed = domains.inner.store.remove_mail_domains_of(&org.id).await?;
                if !removed.is_empty() {
                    tracing::warn!(org = %org.slug, domains = removed.len(), "the purge of this org was cut; its mail domains are removed now");
                }
            }
        }
        domains.reload_table().await?;
        Ok(domains)
    }

    /// The table of the MX route.
    #[must_use]
    pub fn table(&self) -> DomainTable {
        self.inner.table.clone()
    }

    /// The slug of the org of the verified mail domain `domain`: `None` for a pending or unknown domain, and for a
    /// domain of a hidden, archived, purging or purged org (the rule of `has_name`).
    #[must_use]
    pub fn org_of(&self, domain: &str) -> Option<String> {
        self.inner.table.org_of(domain)
    }

    /// The count of runs of [`MailDomains::check_due`] that ended.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn round_count(&self) -> u64 {
        *self.inner.rounds.borrow()
    }

    /// Ends when at least `n` runs of [`MailDomains::check_due`] ended.
    #[cfg(feature = "test-support")]
    pub async fn rounds(&self, n: u64) {
        let mut rounds = self.inner.rounds.subscribe();
        // The sender lives in `self`.
        let _ = rounds.wait_for(|count| *count >= n).await;
    }

    /// The slug host of `slug`: the name that the TXT proof names.
    fn target(&self, slug: &str) -> String {
        format!("{slug}.{}", self.inner.settings.base_domain)
    }

    /// The MX host of the router, in the normal form.
    fn mx_host(&self) -> Option<String> {
        self.inner.settings.mail.mx_hostname.as_deref().map(normal_name)
    }

    /// The records of the proof of `domain` for the org `slug`.
    fn records(&self, slug: &str, domain: &str) -> Value {
        json!({
            "mx": { "name": domain, "exchange": self.mx_host() },
            "txt": { "name": format!("{TXT_LABEL}{domain}"), "value": format!("{TXT_VALUE}{}", self.target(slug)) },
        })
    }

    /// The view of `row` of the org `slug` in an answer.
    fn view(&self, slug: &str, row: &NameRow) -> Value {
        json!({
            "name": row.name,
            "state": row.state.as_str(),
            "addedAt": row.added_at,
            "checkedAt": row.checked_at,
            "verifiedAt": row.verified_at,
            "fails": row.fails,
            "records": self.records(slug, &row.name),
        })
    }

    /// The normal form of `raw` for an op that adds or proves a domain.
    fn domain_for_op(&self, raw: &str) -> Result<String, AdminError> {
        if self.mx_host().is_none() {
            return Err(no_mx_host());
        }
        let settings = &self.inner.settings;
        check_name(raw, &settings.base_domain, settings.mail.mx_hostname.as_deref()).map_err(refusal)
    }

    /// `org domain add` (9-3 rulings 14 and 16): a new `pending` row of the org `org`. The answer gives the records of
    /// the proof. The caller holds the admin lock of the slug.
    ///
    /// # Errors
    /// `not_configured`, `invalid_domain`, `under_base`, `domain_taken`, `limit`, or a code of the store.
    pub async fn add(&self, org: &OrgRow, raw: &str) -> Result<Value, AdminError> {
        let domain = self.domain_for_op(raw)?;
        let now = self.inner.timer.now_ms();
        let added = {
            let _org = self.inner.lifecycle.hold(&org.slug).await;
            let limit = self.inner.settings.mail.domains_per_org;
            self.inner.store.add_mail_domain(&org.id, &domain, now, limit).await.map_err(store_error)?
        };
        self.added(&org.id, &domain, &added, now).await;
        let row = self.inner.store.mail_domain(&domain).await?.ok_or(StoreError::UnknownName).map_err(store_error)?;
        Ok(json!({ "domain": self.view(&org.slug, &row) }))
    }

    /// The events of an add that the store accepted, and the refresh of `domain`.
    async fn added(&self, org: &str, domain: &str, added: &NameAdd, at: i64) {
        let detail = json!({ "name": domain }).to_string();
        if let NameAdd::Replaced { from } = added {
            self.event(from, "mail_domain_replaced", at, &detail).await;
        }
        if *added != NameAdd::Held {
            self.event(org, "mail_domain_added", at, &detail).await;
        }
        self.refresh(domain).await;
    }

    /// `org domain verify` (9-3 rulings 12 and 16): checks both proofs of `raw` for the org `org` now. A row of the org
    /// becomes `verified` with both (a "no" counts as a check of ruling 11); a row of another org moves to the org only
    /// with both. The caller holds the admin lock of the slug.
    ///
    /// # Errors
    /// `dns_failed` (nothing is written), `unknown_domain` (also when the row was removed during the lookup),
    /// `domain_taken` (another org holds the domain, and its proof does not name this org), `limit`, or a code of the
    /// store.
    pub async fn verify(&self, org: &OrgRow, raw: &str) -> Result<Value, AdminError> {
        let domain = self.domain_for_op(raw)?;
        let row = self.inner.store.mail_domain(&domain).await?.ok_or(StoreError::UnknownName).map_err(store_error)?;
        let proof = self.prove(&domain, &org.slug).await;
        let now = self.inner.timer.now_ms();
        match proof {
            Proof::Failed => return Err(dns_failed()),
            Proof::NotProved if row.org != org.id => {
                return Err(AdminError::new(
                    "domain_taken",
                    409,
                    "another org holds this mail domain, and its DNS proof does not name this org",
                ));
            }
            _ => {}
        }
        let proved = proof == Proof::Proved;
        if row.org == org.id {
            let checked = {
                let _org = self.inner.lifecycle.hold(&org.slug).await;
                self.inner.store.record_mail_domain_check(&domain, &org.id, proved, now, DEMOTE_AFTER).await?
            };
            match checked {
                HostCheck::Gone => return Err(store_error(StoreError::UnknownName)),
                HostCheck::Demoted => {
                    tracing::warn!(org = %org.slug, domain = %domain, event = "mail_domain_lost", "the DNS proof of a mail domain is gone three checks in a row; the domain is pending again");
                }
                _ => {}
            }
        } else {
            let _org = self.inner.lifecycle.hold(&org.slug).await;
            let limit = self.inner.settings.mail.domains_per_org;
            self.inner.store.move_mail_domain(&domain, &row.org, &org.id, now, limit).await.map_err(store_error)?;
            tracing::info!(org = %org.slug, domain = %domain, "a mail domain moved to the org that its DNS proof names");
        }
        self.refresh(&domain).await;
        let row = self.inner.store.mail_domain(&domain).await?.filter(|row| row.org == org.id);
        let row = row.ok_or(StoreError::UnknownName).map_err(store_error)?;
        Ok(json!({ "domain": self.view(&org.slug, &row), "proved": proved }))
    }

    /// `org domain remove`: removes the row `raw` of the org `org`; its TLS name goes after the row.
    ///
    /// # Errors
    /// `unknown_domain`, or a code of the store.
    pub async fn remove(&self, org: &OrgRow, raw: &str) -> Result<Value, AdminError> {
        let domain = normal_name(raw);
        {
            let _org = self.inner.lifecycle.hold(&org.slug).await;
            self.inner.store.remove_mail_domain(&domain, &org.id).await.map_err(store_error)?;
        }
        self.removed(&org.id, &domain).await;
        Ok(json!({ "removed": domain }))
    }

    /// The event of a removed row, and the refresh of `domain`.
    async fn removed(&self, org: &str, domain: &str) {
        self.event(org, "mail_domain_removed", self.inner.timer.now_ms(), &json!({ "name": domain }).to_string()).await;
        self.refresh(domain).await;
    }

    /// `org domain list`: each mail domain of the org `org`, with the records of its proof.
    ///
    /// # Errors
    /// A code of the store.
    pub async fn list(&self, org: &OrgRow) -> Result<Value, AdminError> {
        let rows = self.inner.store.mail_domains_of(&org.id).await?;
        let rows: Vec<Value> = rows.iter().map(|row| self.view(&org.slug, row)).collect();
        Ok(json!({ "domains": rows }))
    }

    /// A `Claim` of the kind `mail-domain` of the org `slug` (9-3 ruling 14; checklist 10): a new `pending` row when the
    /// name rules and the limit pass. It never verifies a row and never takes a row of another org. Gives the row to
    /// check at once, or `None` when the org holds the row already (no change).
    ///
    /// # Errors
    /// The code of the refusal: `not_configured`, `invalid_domain`, `under_base`, `bad_status`, `domain_taken`,
    /// `limit`, or a code of the store.
    pub(crate) async fn claim(&self, slug: &str, raw: &str) -> Result<Option<ClaimCheck>, &'static str> {
        let domain = self.domain_for_op(raw).map_err(|error| error.code)?;
        let now = self.inner.timer.now_ms();
        let (org, added) = {
            let _org = self.inner.lifecycle.hold(slug).await;
            let org = claimer(&self.inner.store, slug).await?;
            let limit = self.inner.settings.mail.domains_per_org;
            let added = self.inner.store.add_mail_domain(&org.id, &domain, now, limit).await.map_err(|error| store_error(error).code)?;
            (org, added)
        };
        if added == NameAdd::Held {
            return Ok(None);
        }
        self.added(&org.id, &domain, &added, now).await;
        let row = self.inner.store.mail_domain(&domain).await.map_err(|error| error.code())?.filter(|row| row.org == org.id);
        Ok(row.map(|row| ClaimCheck { row, org }))
    }

    /// The check at once of a row that a claim added: as a check again.
    pub(crate) async fn check_claimed(&self, check: ClaimCheck) {
        self.check_one(&check.row, &check.org).await;
    }

    /// A `Release` of the kind `mail-domain` of the org `slug` (9-3 ruling 14; checklist 10): removes the row only when
    /// the org holds it. True when a row was removed.
    ///
    /// # Errors
    /// A failure of the store.
    pub(crate) async fn release_claim(&self, slug: &str, raw: &str) -> Result<bool, StoreError> {
        let domain = normal_name(raw);
        let org = {
            let _org = self.inner.lifecycle.hold(slug).await;
            let Some(org) = self.inner.store.org_by_slug(slug).await? else { return Ok(false) };
            match self.inner.store.remove_mail_domain(&domain, &org.id).await {
                Ok(()) => org,
                Err(StoreError::UnknownName) => return Ok(false),
                Err(error) => return Err(error),
            }
        };
        self.removed(&org.id, &domain).await;
        Ok(true)
    }

    /// After a change of the status or of the flag `hidden` of `org`: the purge removes its domains under the org lock;
    /// each other change makes the table and the TLS names of its domains follow the org. The table is read again once,
    /// also when the rows of the org cannot be read or removed (it reads each row itself).
    ///
    /// # Errors
    /// The failure of the store when the rows of a purged org cannot be removed (the purge stops, and the org stays
    /// `purging`).
    pub async fn org_changed(&self, org: &OrgRow) -> Result<(), StoreError> {
        let domains = if org.purged || org.status == OrgStatus::Purging {
            let removed = {
                let _org = self.inner.lifecycle.hold(&org.slug).await;
                self.inner.store.remove_mail_domains_of(&org.id).await
            };
            match removed {
                Ok(domains) => domains,
                Err(error) => {
                    self.reload_table_logged().await;
                    return Err(error);
                }
            }
        } else {
            match self.inner.store.mail_domains_of(&org.id).await {
                Ok(rows) => rows.into_iter().map(|row| row.name).collect(),
                Err(error) => {
                    tracing::error!(org = %org.slug, error = %error, "the mail domains of the org cannot be read; their TLS names did not change");
                    self.reload_table_logged().await;
                    return Ok(());
                }
            }
        };
        if domains.is_empty() {
            return Ok(());
        }
        self.refresh_all(&domains).await;
        Ok(())
    }

    /// One run of the checks again (9-3 ruling 11): each row whose time came is proved again, `ROWS_AT_ONCE` at a
    /// time; a row of an org with no name (`has_name`) is not checked. Gives the count of rows that it checked.
    pub async fn check_due(&self) -> usize {
        if let Err(error) = self.reload_table().await {
            tracing::error!(error = %error, "the store cannot read the mail domains; the table of the MX route did not change");
        }
        let checked = self.check_due_rows().await;
        self.inner.rounds.send_modify(|count| *count += 1);
        checked
    }

    async fn check_due_rows(&self) -> usize {
        if self.mx_host().is_none() {
            return 0;
        }
        let (rows, orgs) = match (self.inner.store.mail_domains().await, self.inner.store.orgs().await) {
            (Ok(rows), Ok(orgs)) => (rows, orgs),
            (Err(error), _) | (_, Err(error)) => {
                tracing::error!(error = %error, "the store cannot read the mail domains; no check runs now");
                return 0;
            }
        };
        let orgs: HashMap<String, OrgRow> = orgs.into_iter().map(|org| (org.id.clone(), org)).collect();
        let now = self.inner.timer.now_ms();
        let due: Vec<(NameRow, OrgRow)> = rows
            .into_iter()
            .filter(|row| {
                let every = if row.state == NameState::Pending { PENDING_EVERY } else { VERIFIED_EVERY };
                now.saturating_sub(row.checked_at.unwrap_or(row.added_at)) >= millis(every)
            })
            // A domain of an org with no name (hidden, archived, purging, purged) cannot route: no DNS place for it.
            .filter_map(|row| orgs.get(&row.org).filter(|org| has_name(org)).cloned().map(|org| (row, org)))
            .collect();
        let count = due.len();
        let mut running = std::collections::VecDeque::new();
        for (row, org) in due {
            if running.len() >= ROWS_AT_ONCE
                && let Some(first) = running.pop_front()
            {
                let _ = first.await;
            }
            let domains = self.clone();
            running.push_back(ferrobase_spawn::spawn(async move { domains.check_one(&row, &org).await }));
        }
        for task in running {
            let _ = task.await;
        }
        count
    }

    /// The check of `row` of `org`: a definitive answer is written in one transaction that reads the row again.
    async fn check_one(&self, row: &NameRow, org: &OrgRow) {
        let proof = self.prove(&row.name, &org.slug).await;
        if proof == Proof::Failed {
            tracing::info!(org = %org.slug, domain = %row.name, code = "dns_failed", "the DNS gave no definitive answer for a mail domain; its state stays");
            return;
        }
        let now = self.inner.timer.now_ms();
        let checked = {
            let _org = self.inner.lifecycle.hold(&org.slug).await;
            self.inner.store.record_mail_domain_check(&row.name, &org.id, proof == Proof::Proved, now, DEMOTE_AFTER).await
        };
        match checked {
            Ok(HostCheck::Demoted) => {
                tracing::warn!(org = %org.slug, domain = %row.name, event = "mail_domain_lost", "the DNS proof of a mail domain is gone three checks in a row; the domain is pending again");
                self.refresh(&row.name).await;
            }
            Ok(HostCheck::Verified { newly: true }) => self.refresh(&row.name).await,
            Ok(_) => {}
            Err(error) => {
                tracing::error!(org = %org.slug, domain = %row.name, error = %error, "the check of a mail domain cannot be written");
            }
        }
    }

    /// Runs [`MailDomains::check_due`] each [`CHECK_TICK`] on the timer, until the drop of the returned [`Every`].
    ///
    /// # Errors
    /// None in practice: the period is not 0.
    pub fn start_checks(&self) -> Result<Every, TimerError> {
        let domains = self.clone();
        every("mail domain checks", Arc::clone(&self.inner.timer), CHECK_TICK, move || {
            let domains = domains.clone();
            Box::pin(async move {
                domains.check_due().await;
            })
        })
    }

    /// The two proofs of `domain` for the org `slug` (Q4): the MX and the TXT lookups run at once. Both must prove;
    /// an answer that is not definitive gives [`Proof::Failed`] (no state changes).
    async fn prove(&self, domain: &str, slug: &str) -> Proof {
        let Some(mx_host) = self.mx_host() else { return Proof::Failed };
        let txt_name = format!("{TXT_LABEL}{domain}");
        let hostnames = &self.inner.hostnames;
        let (mx, txt) = tokio::join!(hostnames.lookup(|dns| dns.mx(domain)), hostnames.lookup(|dns| dns.txt(&txt_name)));
        let expected_txt = format!("{TXT_VALUE}{}", self.target(slug));
        let mx_proves = matches!(&mx, Lookup::Records(exchanges) if exchanges.iter().any(|found| normal_name(found) == mx_host));
        let txt_proves = matches!(&txt, Lookup::Records(texts) if texts.contains(&expected_txt));
        if mx == Lookup::Failed || txt == Lookup::Failed {
            Proof::Failed
        } else if mx_proves && txt_proves {
            Proof::Proved
        } else {
            Proof::NotProved
        }
    }

    /// Writes the event `kind` of the org `org`; a failure has one `error` line (the change is made).
    async fn event(&self, org: &str, kind: &str, at: i64, detail: &str) {
        if let Err(error) = self.inner.store.add_event(org, kind, at, Some(detail)).await {
            tracing::error!(kind, error = %error, "the event of a mail domain cannot be written");
        }
    }

    /// After a committed change of `domain`: the table of the MX route, then the TLS name `mail.<domain>` (ACME mode),
    /// from the store. A name that the router still wants for another reason is not released.
    async fn refresh(&self, domain: &str) {
        self.refresh_all(&[domain.to_owned()]).await;
    }

    /// [`MailDomains::refresh`] for each domain of `domains`, with one read of each list of the store.
    async fn refresh_all(&self, domains: &[String]) {
        let _one = self.inner.refresh.lock().await;
        let (orgs, mail_domains) = match self.reload_table_locked().await {
            Ok(lists) => lists,
            Err(error) => {
                tracing::error!(error = %error, "the store cannot read the mail domains; the table of the MX route and their TLS names did not change");
                return;
            }
        };
        let Some(tls) = self.inner.tls.as_ref().filter(|tls| tls.is_acme()) else { return };
        let hostnames = match self.inner.store.hostnames().await {
            Ok(rows) => rows,
            Err(error) => {
                tracing::error!(error = %error, "the store cannot read the names of the router; the TLS name did not change");
                return;
            }
        };
        let router = router_names(&self.inner.settings, &NameLists { orgs, hostnames, mail_domains });
        for domain in domains {
            let name = format!("{MAIL_HOST_LABEL}{domain}");
            let wanted = router.wanted.contains(&name);
            let done = if wanted {
                tls.request(&name).await
            } else if router.releases(&name) {
                tls.release(&name).await
            } else {
                Ok(())
            };
            if let Err(error) = done {
                tracing::error!(name, wanted, code = error.code(), "the TLS name of a mail domain did not change");
            }
        }
    }

    /// Reads the table of the MX route again; a failure is logged (the table does not change).
    async fn reload_table_logged(&self) {
        let _one = self.inner.refresh.lock().await;
        self.reload_table_locked_logged().await;
    }

    /// [`MailDomains::reload_table_locked`], with the failure logged; the caller holds the lock of the refresh.
    async fn reload_table_locked_logged(&self) {
        if let Err(error) = self.reload_table_locked().await {
            tracing::error!(error = %error, "the store cannot read the mail domains; the table of the MX route did not change");
        }
    }

    async fn reload_table(&self) -> Result<(), StoreError> {
        let _one = self.inner.refresh.lock().await;
        self.reload_table_locked().await.map(drop)
    }

    /// Reads the table of the MX route from the store, and gives the lists that it read; the caller holds the lock of
    /// the refresh.
    async fn reload_table_locked(&self) -> Result<(HashMap<String, OrgRow>, Vec<NameRow>), StoreError> {
        let orgs = orgs_by_id(&self.inner.store).await?;
        let rows = self.inner.store.mail_domains().await?;
        let map = rows
            .iter()
            .filter(|row| row.state == NameState::Verified)
            .filter_map(|row| {
                let org = orgs.get(&row.org).filter(|org| has_name(org))?;
                Some((row.name.clone(), TableEntry { slug: org.slug.clone(), suspended: org.status == OrgStatus::Suspended }))
            })
            .collect();
        self.inner.table.replace(map);
        Ok((orgs, rows))
    }
}

/// The TLS names that the router must hold for the mail domains `rows` (ACME mode, 9-3 rulings 4 and 18):
/// `mail.<domain>` of each `verified` domain of an org of `orgs` with a name.
pub(crate) fn tls_names<'a>(orgs: &'a HashMap<String, OrgRow>, rows: &'a [NameRow]) -> impl Iterator<Item = String> + 'a {
    rows.iter()
        .filter(|row| row.state == NameState::Verified && orgs.get(&row.org).is_some_and(has_name))
        .map(|row| format!("{MAIL_HOST_LABEL}{}", row.name))
}
