//! The admin socket of the router (plan 9-2, Task 3; rulings 5, 21, 32 and 51): `<root>/control/admin.sock`, mode 0600,
//! HTTP/1.1 with JSON. The CLI (`ferrobase-router --root <dir> org …`) sends one [`AdminOp`] in the body of
//! `POST /admin`, and the router answers one [`AdminAnswer`].
//!
//! The peer check ([`allowed`]) takes the router's own uid and root only (ruling 32): a shard uid is refused, and the
//! connection closes with no answer. A request has [`REQUEST_TIME`] on the router's [`Timer`] to come whole, and a body
//! of at most [`MAX_BODY`] bytes. One request for each connection.
//!
//! The ops of this part change only the store (the status, the flags or the plan, with its event in the same write) and
//! then call a hook of [`AdminHooks`], all under the lock of the slug; the store checks no move of a status, so the ops
//! do (ruling 5). The hooks are no-ops here
//! ([`NoAdminHooks`]): Task 6 fills the close and the change of owner, Task 9 the delete of a purge (ruling 51). An answer
//! never holds a secret: the one-time link of `org create` (Task 9) is the only exception (ruling 21).
use std::{
    collections::{BTreeSet, HashMap},
    convert::Infallible,
    future::Future,
    io,
    os::unix::fs::{FileTypeExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use ferrobase_sync::time::{Every, Timer, TimerError, every};
use http_body_util::{BodyExt as _, Full, LengthLimitError, Limited};
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Bytes, Incoming},
    header::{CONTENT_LENGTH, CONTENT_TYPE, HOST},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    net::{UnixListener, UnixStream},
    sync::{OwnedSemaphorePermit, Semaphore, oneshot},
};

use crate::{
    hostnames::Hostnames,
    mail_domains::MailDomains,
    packages::OPERATION_RESTORING,
    rollout::{RolloutError, RolloutStart, Rollouts},
    root::Root,
    settings::RouterSettings,
    store::{EventRow, NewOrg, OperationRow, OrgChange, OrgRow, OrgStatus, Store, StoreError},
};

/// The time between two tries of the restores that failed (B2): the time of the idle sweep.
pub const RESTORE_RETRY_EVERY: Duration = crate::idle::SWEEP_EVERY;

/// The path of the admin socket below the root (ruling 3).
pub const ADMIN_SOCKET: &str = "control/admin.sock";

/// The one path of the admin socket.
pub const ADMIN_PATH: &str = "/admin";

/// The largest body of a request, in bytes (checklist 32).
pub const MAX_BODY: usize = 64 * 1024;

/// The time that a request has to come whole, head and body, from the accept (checklist 32).
pub const REQUEST_TIME: Duration = Duration::from_secs(30);

/// The connections that the admin socket serves at a time; the next one waits for a free place.
pub const MAX_CONNECTIONS: usize = 16;

/// The largest answer that the CLI reads, in bytes.
pub const MAX_ANSWER: usize = 16 * 1024 * 1024;

/// The time that the accept loop waits after an accept error (for example no free descriptor) before it tries again.
const ACCEPT_RETRY: Duration = Duration::from_millis(100);

/// True when a peer with `peer_uid` may use the admin socket of a router that runs as `own_uid`: the same uid, or root
/// (ruling 32, the rule of `ferrobase_auth::control::peer_allowed`).
#[must_use]
pub fn allowed(peer_uid: u32, own_uid: u32) -> bool {
    peer_uid == own_uid || peer_uid == 0
}

/// A command of `org package` (ruling 20): a closed list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum PackageCommand {
    /// `ferrobase package install`.
    Install,
    /// `ferrobase package upgrade`.
    Upgrade,
    /// `ferrobase package downgrade`.
    Downgrade,
    /// `ferrobase package uninstall`.
    Uninstall,
    /// `ferrobase package grant`.
    Grant,
    /// `ferrobase package revoke`.
    Revoke,
}

/// One op of the admin socket: the body of `POST /admin`. An unknown op or field is refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", deny_unknown_fields, rename_all_fields = "camelCase")]
pub enum AdminOp {
    /// Makes an org (ruling 21). Task 9 fills it; here it is `not_ready`.
    #[serde(rename = "org.create")]
    OrgCreate {
        /// The slug of the new org.
        slug: String,
        /// The plan.
        plan: String,
        /// The app: a key of `[apps]` of `router.toml`.
        app: String,
        /// The address of the first superuser.
        owner_email: String,
    },
    /// Each org.
    #[serde(rename = "org.list")]
    OrgList,
    /// One org.
    #[serde(rename = "org.show")]
    OrgShow {
        /// The slug.
        slug: String,
    },
    /// `active` to `suspended`, then the hook `on_suspend`.
    #[serde(rename = "org.suspend")]
    OrgSuspend {
        /// The slug.
        slug: String,
    },
    /// `suspended` to `active`.
    #[serde(rename = "org.resume")]
    OrgResume {
        /// The slug.
        slug: String,
    },
    /// Sets the flag `hidden` (a drill org).
    #[serde(rename = "org.hide")]
    OrgHide {
        /// The slug.
        slug: String,
    },
    /// Clears the flag `hidden`.
    #[serde(rename = "org.unhide")]
    OrgUnhide {
        /// The slug.
        slug: String,
    },
    /// `provisioning`, `active` or `suspended` to `archived`, then the hook `on_delete`.
    #[serde(rename = "org.delete")]
    OrgDelete {
        /// The slug.
        slug: String,
    },
    /// `archived` (not purged) to `purging`, then the hook `on_purge`. `confirm` must be the slug.
    #[serde(rename = "org.purge")]
    OrgPurge {
        /// The slug.
        slug: String,
        /// The slug again (`--confirm <slug>`).
        confirm: String,
    },
    /// A new plan; with `now`, the hook `on_plan_now` (close, build, open) for an `active` org.
    #[serde(rename = "org.plan")]
    OrgPlan {
        /// The slug.
        slug: String,
        /// The name of the new plan.
        plan: String,
        /// True: apply the plan now (the org is offline for the build).
        #[serde(default)]
        now: bool,
    },
    /// A supervised package operation (ruling 20). Task 9 fills it; here it is `not_ready`.
    #[serde(rename = "org.package")]
    OrgPackage {
        /// The slug.
        slug: String,
        /// The command.
        command: PackageCommand,
        /// The package specs (for `grant` and `revoke`: `<package:capability>`).
        #[serde(default)]
        specs: Vec<String>,
        /// `--grant <package:capability>`, one for each.
        #[serde(default)]
        grants: Vec<String>,
        /// `--grant-all`.
        #[serde(default)]
        grant_all: bool,
        /// `--dry-run`.
        #[serde(default)]
        dry_run: bool,
        /// `--allow-data-loss`.
        #[serde(default)]
        allow_data_loss: bool,
        /// `--files-gone`.
        #[serde(default)]
        files_gone: bool,
    },
    /// The events of one org.
    #[serde(rename = "org.events")]
    OrgEvents {
        /// The slug.
        slug: String,
    },
    /// The shards of the placement (R-11-2).
    #[serde(rename = "shard.list")]
    ShardList,
    /// Moves an open org to another shard of its key (plan 9-3, ruling 24).
    #[serde(rename = "org.move")]
    OrgMove {
        /// The slug.
        slug: String,
        /// The name of the target shard; `None`: a shard that the placement picks.
        #[serde(default)]
        shard: Option<String>,
    },
    /// Moves each org of a shard to other shards of its key, one at a time, then stops it (plan 9-3, ruling 26).
    #[serde(rename = "shard.drain")]
    ShardDrain {
        /// The name of the shard.
        name: String,
    },
    /// Starts a rollout of a binary of `bin/` (plan 9-3, ruling 30).
    #[serde(rename = "upgrade.start")]
    UpgradeStart {
        /// The SHA-256 in lower hex of the binary.
        binary: String,
        /// The most orgs at one time; `None`: 2, at most `router.moves.concurrency`.
        #[serde(default)]
        parallel: Option<u32>,
        /// The slugs of the orgs; `None`: each `active` org with another binary.
        #[serde(default)]
        orgs: Option<Vec<String>>,
    },
    /// The open (or else the last) rollout and its orgs.
    #[serde(rename = "upgrade.status")]
    UpgradeStatus,
    /// Halts the active rollout.
    #[serde(rename = "upgrade.halt")]
    UpgradeHalt,
    /// Makes the halted rollout active again.
    #[serde(rename = "upgrade.resume")]
    UpgradeResume,
    /// Moves an org back to its binary of the start of its last rollout.
    #[serde(rename = "upgrade.revert")]
    UpgradeRevert {
        /// The slug.
        slug: String,
    },
    /// Adds a `pending` custom host name (plan 9-3, rulings 9 and 14).
    #[serde(rename = "org.hostname.add")]
    OrgHostnameAdd {
        /// The slug.
        slug: String,
        /// The host name.
        name: String,
    },
    /// Checks the DNS proof of a custom host name now (plan 9-3, rulings 10 and 12).
    #[serde(rename = "org.hostname.verify")]
    OrgHostnameVerify {
        /// The slug.
        slug: String,
        /// The host name.
        name: String,
    },
    /// Removes a custom host name of the org.
    #[serde(rename = "org.hostname.remove")]
    OrgHostnameRemove {
        /// The slug.
        slug: String,
        /// The host name.
        name: String,
    },
    /// Makes a verified custom host name the primary name of the org, or clears it with no name (plan 9-3, ruling 13).
    #[serde(rename = "org.hostname.primary")]
    OrgHostnamePrimary {
        /// The slug.
        slug: String,
        /// The host name; `None` clears the primary name.
        #[serde(default)]
        name: Option<String>,
    },
    /// The custom host names of the org.
    #[serde(rename = "org.hostname.list")]
    OrgHostnameList {
        /// The slug.
        slug: String,
    },
    /// Adds a `pending` mail domain (plan 9-3, rulings 14 and 16).
    #[serde(rename = "org.domain.add")]
    OrgDomainAdd {
        /// The slug.
        slug: String,
        /// The mail domain.
        name: String,
    },
    /// Checks the DNS proof of a mail domain now (the MX record and the TXT record, plan 9-3 ruling 16).
    #[serde(rename = "org.domain.verify")]
    OrgDomainVerify {
        /// The slug.
        slug: String,
        /// The mail domain.
        name: String,
    },
    /// Removes a mail domain of the org.
    #[serde(rename = "org.domain.remove")]
    OrgDomainRemove {
        /// The slug.
        slug: String,
        /// The mail domain.
        name: String,
    },
    /// The mail domains of the org.
    #[serde(rename = "org.domain.list")]
    OrgDomainList {
        /// The slug.
        slug: String,
    },
}

/// The error of an answer: a fixed code and a text with no secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdminFailure {
    /// The fixed code, for example `bad_status`.
    pub code: String,
    /// What went wrong.
    pub message: String,
}

/// The answer of the admin socket: `{"ok": true, "result": …}` or `{"ok": false, "error": {code, message}}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdminAnswer {
    /// True when the op was done.
    pub ok: bool,
    /// The result of a done op.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    /// The error of a refused op.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<AdminFailure>,
}

/// An error of an op: a fixed code, the HTTP status of the answer, and a text with no secret.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{code}: {message}")]
pub struct AdminError {
    /// The fixed code.
    pub code: &'static str,
    /// The HTTP status.
    pub status: u16,
    /// What went wrong.
    pub message: String,
}

impl AdminError {
    /// An error with the fixed code `code`, the HTTP status `status` and the text `message` (no secret).
    #[must_use]
    pub fn new(code: &'static str, status: u16, message: impl Into<String>) -> AdminError {
        AdminError { code, status, message: message.into() }
    }

    fn not_ready(op: &str) -> AdminError {
        AdminError::new("not_ready", 503, format!("this router does not do {op} yet"))
    }

    fn bad_status(org: &OrgRow, op: &str, needs: &str) -> AdminError {
        let purged = if org.purged { " (purged)" } else { "" };
        AdminError::new("bad_status", 409, format!("the org {} is {}{purged}; {op} needs {needs}", org.slug, org.status))
    }
}

impl From<StoreError> for AdminError {
    fn from(error: StoreError) -> AdminError {
        let status = match error {
            StoreError::UnknownOrg => 404,
            StoreError::InvalidSlug | StoreError::SlugReserved => 400,
            StoreError::SlugTaken => 409,
            _ => 500,
        };
        AdminError::new(error.code(), status, error.to_string())
    }
}

/// The error of a hook; its text names no secret.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct HookError(pub String);

/// The future of a hook.
pub type HookFuture<'a> = Pin<Box<dyn Future<Output = Result<(), HookError>> + Send + 'a>>;

/// The future of an op hook that gives a result: the result goes into the answer.
pub type OpFuture<'a> = Pin<Box<dyn Future<Output = Result<Value, AdminError>> + Send + 'a>>;

/// The fields of `org package` (ruling 20): the closed list of its flags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageOp {
    /// The command.
    pub command: PackageCommand,
    /// The specs.
    pub specs: Vec<String>,
    /// `--grant`.
    pub grants: Vec<String>,
    /// `--grant-all`.
    pub grant_all: bool,
    /// `--dry-run`.
    pub dry_run: bool,
    /// `--allow-data-loss`.
    pub allow_data_loss: bool,
    /// `--files-gone`.
    pub files_gone: bool,
}

/// The work of an op after its change of the store (ruling 51). Each hook gets the org row after the change, and is
/// called once for each op that passes. A hook that fails does not undo the change of the store: the answer gives its
/// error, and the org stays in its new status.
///
/// Each hook runs under the admin lock of its slug, which the op took before its check of the status: a second op on
/// the same slug waits until the first op's hook ended; an op on another slug does not wait. Task 6's per-org lock
/// (checklist 1) is taken inside this lock, never the reverse: a hook may take the org lock, and a path of Task 6 that
/// holds an org lock never waits for an admin lock. (Or Task 6 uses this one lock; then there is one order only.)
pub trait AdminHooks: Send + Sync {
    /// After `org suspend`: Task 6 closes the org and gives its directory back to the router's uid.
    fn on_suspend<'a>(&'a self, org: &'a OrgRow) -> HookFuture<'a>;
    /// After `org delete`: Task 6 closes the org and gives its directory back to the router's uid.
    fn on_delete<'a>(&'a self, org: &'a OrgRow) -> HookFuture<'a>;
    /// After the `purging` row of `org purge`: Task 9 deletes the org directory and marks the org purged.
    fn on_purge<'a>(&'a self, org: &'a OrgRow) -> HookFuture<'a>;
    /// After `org plan --now`: Task 6 closes the org, builds it with the new plan, and opens it.
    fn on_plan_now<'a>(&'a self, org: &'a OrgRow) -> HookFuture<'a>;
    /// `org create` of the `provisioning` org `org` (ruling 21): the directories, the first build, the open and the
    /// first superuser with the address `owner_email`. Gives the result of the owner (the one-time link). The op sets
    /// `active` after it. By default `not_ready`.
    fn on_create<'a>(&'a self, org: &'a OrgRow, owner_email: &'a str) -> OpFuture<'a> {
        let _ = (org, owner_email);
        Box::pin(std::future::ready(Err(AdminError::not_ready("org create"))))
    }
    /// After `org create` moved the org `org` to `active` (plan 9-3, ruling 4): the TLS service asks for the name of the
    /// org. A failure does not undo the create: the op writes one `error` line and keeps its answer (the one-time link of
    /// the owner). By default nothing.
    fn on_activate<'a>(&'a self, org: &'a OrgRow) -> HookFuture<'a> {
        let _ = org;
        Box::pin(std::future::ready(Ok(())))
    }
    /// After `org hide` or `org unhide` wrote the flag of `org` (plan 9-3, ruling 4): the TLS service releases the name
    /// of a hidden org and asks again for the name of a shown one. A failure gives `hook_failed`; the flag stays, and the
    /// next router start makes the names agree with it. By default nothing.
    fn on_hidden<'a>(&'a self, org: &'a OrgRow) -> HookFuture<'a> {
        let _ = org;
        Box::pin(std::future::ready(Ok(())))
    }
    /// `org package` of the `active` org `org` (ruling 20). By default `not_ready`.
    fn on_package<'a>(&'a self, org: &'a OrgRow, op: &'a PackageOp) -> OpFuture<'a> {
        let _ = (org, op);
        Box::pin(std::future::ready(Err(AdminError::not_ready("org package"))))
    }
    /// `shard list` (R-11-2): `{"shards":[…]}`, one entry for each shard of the placement. By default `not_ready`.
    fn on_shard_list(&self) -> OpFuture<'_> {
        Box::pin(std::future::ready(Err(AdminError::not_ready("shard list"))))
    }
    /// `org move` of `org` to the shard `shard`, or to a shard that the placement picks (plan 9-3, ruling 24):
    /// `{"outcome": …}`. By default `not_ready`.
    fn on_org_move<'a>(&'a self, org: &'a OrgRow, shard: Option<&'a str>) -> OpFuture<'a> {
        let _ = (org, shard);
        Box::pin(std::future::ready(Err(AdminError::not_ready("org move"))))
    }
    /// `shard drain` of the shard `name` (plan 9-3, ruling 26): what the drain did. By default `not_ready`.
    fn on_shard_drain<'a>(&'a self, name: &'a str) -> OpFuture<'a> {
        let _ = name;
        Box::pin(std::future::ready(Err(AdminError::not_ready("shard drain"))))
    }
    /// The next try of the restore of `operation` of `org` (B2): an earlier restore failed and left it
    /// [`OPERATION_RESTORING`], and no op holds the slug now. By default nothing.
    fn on_retry_restore<'a>(&'a self, org: &'a OrgRow, operation: &'a OperationRow) -> HookFuture<'a> {
        let _ = (org, operation);
        Box::pin(std::future::ready(Ok(())))
    }
}

/// The hooks of this part: each does nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoAdminHooks;

impl AdminHooks for NoAdminHooks {
    fn on_suspend<'a>(&'a self, _org: &'a OrgRow) -> HookFuture<'a> {
        Box::pin(std::future::ready(Ok(())))
    }

    fn on_delete<'a>(&'a self, _org: &'a OrgRow) -> HookFuture<'a> {
        Box::pin(std::future::ready(Ok(())))
    }

    fn on_purge<'a>(&'a self, _org: &'a OrgRow) -> HookFuture<'a> {
        Box::pin(std::future::ready(Ok(())))
    }

    fn on_plan_now<'a>(&'a self, _org: &'a OrgRow) -> HookFuture<'a> {
        Box::pin(std::future::ready(Ok(())))
    }
}

/// The note of the answer of `org purge` (ruling 5).
const PURGE_NOTE: &str = "the purge deletes the directory of the org, with its local backups in <data>/backups/local";

/// The note of the answer of `org plan --now` (ruling 7).
const PLAN_NOW_NOTE: &str = "the org is offline for the build: the router closes it, builds it with the new plan, and opens it";

/// The note of the answer of `org plan` with no `--now` (ruling 7).
const PLAN_NOTE: &str = "the new plan applies at the next open of the org, after a new build";

/// The ops of the admin socket over the store of the router.
pub struct Admin {
    store: Store,
    plans: BTreeSet<String>,
    apps: BTreeSet<String>,
    hooks: Arc<dyn AdminHooks>,
    timer: Arc<dyn Timer>,
    /// The lock of each slug that an op changes now (the lock of [`AdminHooks`]): the check, the change and the hook of
    /// one op are one step for the other ops on that slug. An entry goes when no op holds or waits for it.
    locks: Arc<SlugLocks>,
    /// The count of the waits for a slug lock that started: a test waits on it.
    lock_waits: tokio::sync::watch::Sender<u64>,
    /// The slugs of the orgs with the status `purging` at the start: their purge goes on (Task 9).
    resume_purges: Vec<String>,
    /// The count of request heads that came: a test waits on it before it moves its clock.
    heads: tokio::sync::watch::Sender<u64>,
    /// The custom host names (plan 9-3, Task 5); `None`: the ops `org hostname …` are `not_ready`.
    hostnames: Option<Hostnames>,
    /// The mail domains (plan 9-3, Task 6); `None`: the ops `org domain …` are `not_ready`.
    mail_domains: Option<MailDomains>,
    /// The rollouts (plan 9-3, Task 10); `None`: the ops `upgrade …` are `not_ready`.
    rollouts: Option<Rollouts>,
}

impl std::fmt::Debug for Admin {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Admin").field("plans", &self.plans).field("resume_purges", &self.resume_purges).finish_non_exhaustive()
    }
}

impl Admin {
    /// The ops over `store`, with the plans of `settings`, the hooks `hooks` and the timer `timer`. It reads the orgs
    /// with the status `purging`: a purge that a restart cut goes on ([`Admin::resume_purges`], ruling 5).
    ///
    /// # Errors
    ///
    /// A failure of the store.
    pub async fn start(
        store: Store,
        settings: &RouterSettings,
        hooks: Arc<dyn AdminHooks>,
        timer: Arc<dyn Timer>,
    ) -> Result<Admin, StoreError> {
        let resume_purges = store.orgs().await?.into_iter().filter(|org| org.status == OrgStatus::Purging).map(|org| org.slug).collect();
        Ok(Admin {
            store,
            plans: settings.plans.keys().cloned().collect(),
            apps: settings.app_dirs.keys().cloned().collect(),
            hooks,
            timer,
            locks: Arc::new(Mutex::new(HashMap::new())),
            lock_waits: tokio::sync::watch::Sender::new(0),
            resume_purges,
            heads: tokio::sync::watch::Sender::new(0),
            hostnames: None,
            mail_domains: None,
            rollouts: None,
        })
    }

    /// The same ops with the rollouts `rollouts` (plan 9-3, Task 10): the ops `upgrade …`.
    #[must_use]
    pub fn with_rollouts(mut self, rollouts: Rollouts) -> Admin {
        self.rollouts = Some(rollouts);
        self
    }

    /// An op `upgrade …`. A start and a resume run the rollout on its own task: the answer does not wait for it.
    async fn upgrade(&self, op: AdminOp) -> Result<Value, AdminError> {
        let Some(rollouts) = &self.rollouts else { return Err(AdminError::not_ready("upgrade")) };
        let refused = |error: RolloutError| AdminError::new(error.code(), error.status(), error.to_string());
        let run = |rollouts: &Rollouts| {
            let rollouts = rollouts.clone();
            // A worker of the router, not of the client: it ends when the rollout is done or halted, and holds no lock
            // of an admin op.
            drop(ferrobase_spawn::spawn_detached(async move { rollouts.run_until_idle().await }));
        };
        match op {
            AdminOp::UpgradeStart { binary, parallel, orgs } => {
                let id = rollouts.start(RolloutStart { binary, parallel, orgs }).await.map_err(refused)?;
                run(rollouts);
                Ok(json!({ "rollout": id }))
            }
            AdminOp::UpgradeResume => {
                let id = rollouts.resume().await.map_err(refused)?;
                run(rollouts);
                Ok(json!({ "rollout": id }))
            }
            AdminOp::UpgradeHalt => Ok(json!({ "rollout": rollouts.halt().await.map_err(refused)? })),
            AdminOp::UpgradeStatus => rollouts.status().await.map_err(refused),
            AdminOp::UpgradeRevert { slug } => {
                let lock = self.lock_slug(&slug).await;
                let rollouts = rollouts.clone();
                // On its own task, as `org move`: a client that goes away does not free the slug while the move runs.
                let task = ferrobase_spawn::spawn(async move {
                    let _lock = lock;
                    rollouts.revert(&slug).await
                });
                task.await.map_err(|error| op_stopped(&error))?.map_err(refused)
            }
            _ => Err(AdminError::not_ready("this op")),
        }
    }

    /// The same ops with the custom host names `hostnames` (plan 9-3, Task 5): the ops `org hostname …`, and after each
    /// change of the status or of the flag `hidden` of an org, its names follow it ([`Hostnames::org_changed`]).
    #[must_use]
    pub fn with_hostnames(mut self, hostnames: Hostnames) -> Admin {
        self.hostnames = Some(hostnames);
        self
    }

    /// The same ops with the mail domains `mail_domains` (plan 9-3, Task 6): the ops `org domain …`, and after each
    /// change of the status or of the flag `hidden` of an org, its domains follow it ([`MailDomains::org_changed`]).
    #[must_use]
    pub fn with_mail_domains(mut self, mail_domains: MailDomains) -> Admin {
        self.mail_domains = Some(mail_domains);
        self
    }

    /// The names of the orgs that follow a change of an org.
    fn names(&self) -> Names {
        Names { hostnames: self.hostnames.clone(), mail_domains: self.mail_domains.clone() }
    }

    /// An op `org domain …` of the org `slug`, under the lock of the slug. An add and a verify need an org that is
    /// `provisioning`, `active` or `suspended`; a remove and a list take any org.
    async fn domain(&self, slug: &str, op: DomainOp<'_>) -> Result<Value, AdminError> {
        let Some(domains) = &self.mail_domains else { return Err(AdminError::not_ready("org domain")) };
        let _lock = self.lock_slug(slug).await;
        let org = self.org(slug).await?;
        let changes = matches!(op, DomainOp::Add(_) | DomainOp::Verify(_));
        let live = !org.purged && matches!(org.status, OrgStatus::Provisioning | OrgStatus::Active | OrgStatus::Suspended);
        if changes && !live {
            return Err(AdminError::bad_status(&org, "org domain", "provisioning, active or suspended"));
        }
        match op {
            DomainOp::Add(name) => domains.add(&org, name).await,
            DomainOp::Verify(name) => domains.verify(&org, name).await,
            DomainOp::Remove(name) => domains.remove(&org, name).await,
            DomainOp::List => domains.list(&org).await,
        }
    }

    /// An op `org hostname …` of the org `slug`, under the lock of the slug. An add, a verify and a primary need an org
    /// that is `provisioning`, `active` or `suspended`; a remove and a list take any org.
    async fn hostname(&self, slug: &str, op: HostnameOp<'_>) -> Result<Value, AdminError> {
        let Some(hostnames) = &self.hostnames else { return Err(AdminError::not_ready("org hostname")) };
        let _lock = self.lock_slug(slug).await;
        let org = self.org(slug).await?;
        let changes = matches!(op, HostnameOp::Add(_) | HostnameOp::Verify(_) | HostnameOp::Primary(_));
        let live = !org.purged && matches!(org.status, OrgStatus::Provisioning | OrgStatus::Active | OrgStatus::Suspended);
        if changes && !live {
            return Err(AdminError::bad_status(&org, "org hostname", "provisioning, active or suspended"));
        }
        match op {
            HostnameOp::Add(name) => hostnames.add(&org, name).await,
            HostnameOp::Verify(name) => hostnames.verify(&org, name).await,
            HostnameOp::Remove(name) => hostnames.remove(&org, name).await,
            HostnameOp::Primary(name) => hostnames.primary(&org, name).await,
            HostnameOp::List => hostnames.list(&org).await,
        }
    }

    /// Ends when at least `n` request heads came to the admin socket: an event that a test waits for (with its hang
    /// guard), so that it moves its clock only after the router read a head.
    #[cfg(feature = "test-support")]
    pub async fn heads(&self, n: u64) {
        let mut seen = self.heads.subscribe();
        // The sender lives as long as `self`, so the wait ends only with the count.
        let _ = seen.wait_for(|count| *count >= n).await;
    }

    /// Ends when at least `n` waits for a slug lock started: an event that a test waits for (with its hang guard).
    #[cfg(feature = "test-support")]
    pub async fn lock_waits(&self, n: u64) {
        let mut seen = self.lock_waits.subscribe();
        // The sender lives as long as `self`, so the wait ends only with the count.
        let _ = seen.wait_for(|count| *count >= n).await;
    }

    /// True when an op holds the lock of `slug` now.
    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn slug_locked(&self, slug: &str) -> bool {
        let locks = self.locks.lock().unwrap_or_else(PoisonError::into_inner);
        locks.get(slug).is_some_and(|lock| lock.try_lock().is_err())
    }

    /// Takes the lock of `slug`: it waits while another op on that slug runs; an op on another slug does not wait.
    async fn lock_slug(&self, slug: &str) -> SlugLock {
        let lock = {
            let mut locks = self.locks.lock().unwrap_or_else(PoisonError::into_inner);
            Arc::clone(locks.entry(slug.to_owned()).or_default())
        };
        self.lock_waits.send_modify(|count| *count += 1);
        let guard = lock.lock_owned().await;
        SlugLock { locks: Arc::clone(&self.locks), slug: slug.to_owned(), guard: Some(guard) }
    }

    /// Takes the lock of `slug` when no other op holds it; `None` else (a package operation is `busy`, ruling 20).
    fn try_lock_slug(&self, slug: &str) -> Option<SlugLock> {
        let lock = {
            let mut locks = self.locks.lock().unwrap_or_else(PoisonError::into_inner);
            Arc::clone(locks.entry(slug.to_owned()).or_default())
        };
        // A failed try means another op holds the entry: it stays for that op, which removes it at its end.
        let guard = lock.try_lock_owned().ok();
        Some(SlugLock { locks: Arc::clone(&self.locks), slug: slug.to_owned(), guard: Some(guard?) })
    }

    /// B2: tries again the restore of each operation that a failed restore left [`OPERATION_RESTORING`], when no op
    /// holds the lock of its slug (an operation that runs holds it, so it is never touched). Gives the slugs that it
    /// tried. A failure has one `error` line, and the next try comes after [`RESTORE_RETRY_EVERY`].
    pub async fn retry_restores(&self) -> Vec<String> {
        let operations = match self.store.open_operations().await {
            Ok(operations) => operations,
            Err(error) => {
                tracing::error!(error = %error, "the store cannot read the operations with no end; no failed restore is tried again");
                return Vec::new();
            }
        };
        // A move row left `closed` (the end of its move was not written) is tried again too (9-3 checklist 23): its org
        // does not open until the row ends. A move that runs holds its org lock; its row is read again under that lock.
        let restoring: Vec<OperationRow> = operations
            .into_iter()
            .filter(|operation| {
                operation.state == OPERATION_RESTORING
                    || (operation.kind == crate::lifecycle::MOVE_KIND && operation.state == crate::lifecycle::MOVE_CLOSED)
            })
            .collect();
        if restoring.is_empty() {
            return Vec::new();
        }
        let orgs = match self.store.orgs().await {
            Ok(orgs) => orgs,
            Err(error) => {
                tracing::error!(error = %error, "the store cannot read the orgs; no failed restore is tried again");
                return Vec::new();
            }
        };
        let mut tried = Vec::new();
        for operation in restoring {
            let Some(org) = orgs.iter().find(|org| org.id == operation.org) else { continue };
            let Some(_lock) = self.try_lock_slug(&org.slug) else { continue };
            if let Err(error) = self.hooks.on_retry_restore(org, &operation).await {
                tracing::error!(org = %org.slug, operation = operation.id, error = %error, "the next try of a failed restore failed");
            }
            tried.push(org.slug.clone());
        }
        tried
    }

    /// Runs [`Admin::retry_restores`] every [`RESTORE_RETRY_EVERY`] on the timer, until the drop of the returned
    /// [`Every`].
    ///
    /// # Errors
    ///
    /// None in practice: the period is not 0.
    pub fn start_restore_retry(self: &Arc<Self>) -> Result<Every, TimerError> {
        let admin = Arc::clone(self);
        every("restore retry", Arc::clone(&self.timer), RESTORE_RETRY_EVERY, move || {
            let admin = Arc::clone(&admin);
            Box::pin(async move {
                admin.retry_restores().await;
            })
        })
    }

    /// The slugs of the orgs whose purge a restart cut: the router goes on with each (Task 9).
    #[must_use]
    pub fn resume_purges(&self) -> &[String] {
        &self.resume_purges
    }

    /// Runs `op` and gives its result.
    ///
    /// # Errors
    ///
    /// An [`AdminError`] with a fixed code: `unknown_org`, `bad_status`, `confirm_mismatch`, `unknown_plan`,
    /// `not_ready`, `hook_failed`, or a code of the store.
    pub async fn run(&self, op: AdminOp) -> Result<Value, AdminError> {
        match op {
            AdminOp::OrgCreate { slug, plan, app, owner_email } => self.create(&slug, &plan, &app, &owner_email).await,
            AdminOp::OrgPackage { slug, command, specs, grants, grant_all, dry_run, allow_data_loss, files_gone } => {
                let op = PackageOp { command, specs, grants, grant_all, dry_run, allow_data_loss, files_gone };
                self.package(&slug, &op).await
            }
            AdminOp::ShardList => self.hooks.on_shard_list().await,
            AdminOp::OrgMove { slug, shard } => self.move_org(&slug, shard.as_deref()).await,
            // The drain takes no slug lock: each move takes the org lock only, which an admin op takes inside its slug
            // lock, so the order of the locks stays one (checklist 1).
            AdminOp::ShardDrain { name } => self.hooks.on_shard_drain(&name).await,
            op @ (AdminOp::UpgradeStart { .. }
            | AdminOp::UpgradeStatus
            | AdminOp::UpgradeHalt
            | AdminOp::UpgradeResume
            | AdminOp::UpgradeRevert { .. }) => self.upgrade(op).await,
            AdminOp::OrgList => {
                let orgs: Vec<Value> = self.store.orgs().await?.iter().map(org_view).collect();
                Ok(json!({ "orgs": orgs }))
            }
            AdminOp::OrgShow { slug } => Ok(json!({ "org": org_view(&self.org(&slug).await?) })),
            AdminOp::OrgEvents { slug } => {
                let org = self.org(&slug).await?;
                let events: Vec<Value> = self.store.events(&org.id).await?.iter().map(event_view).collect();
                Ok(json!({ "events": events }))
            }
            AdminOp::OrgSuspend { slug } => {
                let _lock = self.lock_slug(&slug).await;
                let org = self.move_status(&slug, "org suspend", &[OrgStatus::Active], OrgStatus::Suspended, "suspended").await?;
                hooked(self.hooks.on_suspend(&org).await)?;
                self.names().follow(&org).await?;
                Ok(json!({ "org": org_view(&org) }))
            }
            AdminOp::OrgResume { slug } => {
                let _lock = self.lock_slug(&slug).await;
                let org = self.move_status(&slug, "org resume", &[OrgStatus::Suspended], OrgStatus::Active, "resumed").await?;
                self.names().follow(&org).await?;
                Ok(json!({ "org": org_view(&org) }))
            }
            AdminOp::OrgHide { slug } => self.set_hidden(&slug, true).await,
            AdminOp::OrgUnhide { slug } => self.set_hidden(&slug, false).await,
            AdminOp::OrgDelete { slug } => {
                let _lock = self.lock_slug(&slug).await;
                let from = [OrgStatus::Provisioning, OrgStatus::Active, OrgStatus::Suspended];
                let org = self.move_status(&slug, "org delete", &from, OrgStatus::Archived, "deleted").await?;
                // The certificates of its names go before the close: an archived org has no TLS name.
                self.names().follow(&org).await?;
                hooked(self.hooks.on_delete(&org).await)?;
                Ok(json!({ "org": org_view(&org) }))
            }
            AdminOp::OrgHostnameAdd { slug, name } => self.hostname(&slug, HostnameOp::Add(&name)).await,
            AdminOp::OrgHostnameVerify { slug, name } => self.hostname(&slug, HostnameOp::Verify(&name)).await,
            AdminOp::OrgHostnameRemove { slug, name } => self.hostname(&slug, HostnameOp::Remove(&name)).await,
            AdminOp::OrgHostnamePrimary { slug, name } => self.hostname(&slug, HostnameOp::Primary(name.as_deref())).await,
            AdminOp::OrgHostnameList { slug } => self.hostname(&slug, HostnameOp::List).await,
            AdminOp::OrgDomainAdd { slug, name } => self.domain(&slug, DomainOp::Add(&name)).await,
            AdminOp::OrgDomainVerify { slug, name } => self.domain(&slug, DomainOp::Verify(&name)).await,
            AdminOp::OrgDomainRemove { slug, name } => self.domain(&slug, DomainOp::Remove(&name)).await,
            AdminOp::OrgDomainList { slug } => self.domain(&slug, DomainOp::List).await,
            AdminOp::OrgPurge { slug, confirm } => {
                if confirm != slug {
                    return Err(AdminError::new("confirm_mismatch", 400, "org purge needs --confirm with the slug of the org"));
                }
                self.purge(&slug).await
            }
            AdminOp::OrgPlan { slug, plan, now } => self.set_plan(&slug, &plan, now).await,
        }
    }

    /// `org create` (ruling 21): the `provisioning` row, the hook `on_create`, then `active`. A create that stopped half
    /// way (a `provisioning` org of the same plan and app) runs again with the same slug.
    async fn create(&self, slug: &str, plan: &str, app: &str, owner_email: &str) -> Result<Value, AdminError> {
        if !self.plans.contains(plan) {
            return Err(AdminError::new("unknown_plan", 400, format!("router.toml has no plan {plan}")));
        }
        if !self.apps.contains(app) {
            return Err(AdminError::new("unknown_app", 400, format!("router.toml has no app {app}")));
        }
        let lock = self.lock_slug(slug).await;
        let (store, hooks, timer, names) = (self.store.clone(), Arc::clone(&self.hooks), Arc::clone(&self.timer), self.names());
        let (slug, plan, app, owner_email) = (slug.to_owned(), plan.to_owned(), app.to_owned(), owner_email.to_owned());
        // M6: the lock of the slug goes with the task of the create, so a client that goes away does not free the org
        // while the create runs.
        let task = ferrobase_spawn::spawn(async move {
            let _lock = lock;
            let org = match store.org_by_slug(&slug).await? {
                None => {
                    let new = NewOrg { slug: slug.clone(), plan: plan.clone(), app: app.clone(), hidden: false };
                    store.create_org(new, timer.now_ms()).await?
                }
                Some(row) if row.status == OrgStatus::Provisioning && !row.purged && row.plan == plan && row.app == app => row,
                Some(_) => return Err(StoreError::SlugTaken.into()),
            };
            let owner = hooks.on_create(&org, &owner_email).await?;
            store.change_org(&slug, OrgChange::Status(OrgStatus::Active), "created", timer.now_ms(), None).await?;
            let active = org_of(&store, &slug).await?;
            // The owner link is given one time only: a failed hook must not take the answer away.
            if let Err(error) = hooks.on_activate(&active).await {
                tracing::error!(org = %slug, error = %error, "the hook of the move to active failed; the org is active");
            }
            // A name that was verified while the org was `provisioning` gets its certificate now.
            names.follow(&active).await?;
            Ok::<Value, AdminError>(json!({ "org": org_view(&active), "owner": owner }))
        });
        task.await.map_err(|error| op_stopped(&error))?
    }

    /// `org package` (ruling 20) of an `active` org: `busy` while another op on the slug runs.
    async fn package(&self, slug: &str, op: &PackageOp) -> Result<Value, AdminError> {
        let Some(lock) = self.try_lock_slug(slug) else {
            return Err(AdminError::new("busy", 409, format!("an operation of the org {slug} runs; try again after it")));
        };
        let (store, hooks, slug, op) = (self.store.clone(), Arc::clone(&self.hooks), slug.to_owned(), op.clone());
        // M6: the lock of the slug goes with the task of the operation, so a client that goes away does not free the org
        // while the operation runs: a second operation stays `busy`.
        let task = ferrobase_spawn::spawn(async move {
            let _lock = lock;
            let org = org_of(&store, &slug).await?;
            if org.purged || org.status != OrgStatus::Active {
                return Err(AdminError::bad_status(&org, "org package", "active"));
            }
            let operation = hooks.on_package(&org, &op).await?;
            Ok::<Value, AdminError>(json!({ "org": org_view(&org_of(&store, &slug).await?), "operation": operation }))
        });
        task.await.map_err(|error| op_stopped(&error))?
    }

    /// `org move` (plan 9-3, ruling 24) under the lock of the slug, on its own task: a client that goes away does not
    /// free the slug while the move runs. Any status (not purged): a hidden or a suspended org keeps its state, and the
    /// lifecycle refuses an org that is not open.
    async fn move_org(&self, slug: &str, shard: Option<&str>) -> Result<Value, AdminError> {
        let lock = self.lock_slug(slug).await;
        let (store, hooks, slug, shard) = (self.store.clone(), Arc::clone(&self.hooks), slug.to_owned(), shard.map(str::to_owned));
        let task = ferrobase_spawn::spawn(async move {
            let _lock = lock;
            let org = org_of(&store, &slug).await?;
            if org.purged {
                return Err(AdminError::bad_status(&org, "org move", "an org that is not purged"));
            }
            let moved = hooks.on_org_move(&org, shard.as_deref()).await?;
            Ok::<Value, AdminError>(json!({ "org": org_view(&org_of(&store, &slug).await?), "move": moved }))
        });
        task.await.map_err(|error| op_stopped(&error))?
    }

    /// `org purge` of an `archived` or `purging` org: the status `purging`, then the hook `on_purge`. B3: a purge that a
    /// failed hook cut stays `purging`, and a second `org purge` runs it again.
    async fn purge(&self, slug: &str) -> Result<Value, AdminError> {
        let lock = self.lock_slug(slug).await;
        let (store, hooks, timer, slug) = (self.store.clone(), Arc::clone(&self.hooks), Arc::clone(&self.timer), slug.to_owned());
        let names = self.names();
        // Re-review M1, as M6 for a package: the lock of the slug goes with the task of the purge, so a client that goes
        // away does not free the slug while the delete runs, and a second purge waits for it.
        let task = ferrobase_spawn::spawn(async move {
            let _lock = lock;
            let org = org_of(&store, &slug).await?;
            if org.purged || !matches!(org.status, OrgStatus::Archived | OrgStatus::Purging) {
                return Err(AdminError::bad_status(&org, "org purge", "archived or purging"));
            }
            store.change_org(&slug, OrgChange::Status(OrgStatus::Purging), "purging", timer.now_ms(), None).await?;
            let org = org_of(&store, &slug).await?;
            // The purge frees the custom host names and the mail domains of the org (under the org lock, before
            // `on_purge`), and their certificates go after the rows. A failure stops the purge: the org stays `purging`.
            names.follow(&org).await?;
            hooked(hooks.on_purge(&org).await)?;
            Ok::<Value, AdminError>(json!({ "org": org_view(&org), "note": PURGE_NOTE }))
        });
        task.await.map_err(|error| op_stopped(&error))?
    }

    /// The org `slug`.
    async fn org(&self, slug: &str) -> Result<OrgRow, AdminError> {
        Ok(self.store.org_by_slug(slug).await?.ok_or(StoreError::UnknownOrg)?)
    }

    /// Moves the org `slug` from one status of `from` (not purged) to `to`, with the event `event` in the same write.
    /// The caller holds the lock of `slug`.
    async fn move_status(&self, slug: &str, op: &str, from: &[OrgStatus], to: OrgStatus, event: &str) -> Result<OrgRow, AdminError> {
        let org = self.org(slug).await?;
        if org.purged || !from.contains(&org.status) {
            let needs: Vec<&str> = from.iter().map(|status| status.as_str()).collect();
            return Err(AdminError::bad_status(&org, op, &needs.join(" or ")));
        }
        self.store.change_org(slug, OrgChange::Status(to), event, self.timer.now_ms(), None).await?;
        self.org(slug).await
    }

    /// Sets the flag `hidden` of the org `slug`, with its event in the same write; an org that is purging or purged
    /// keeps its flag.
    async fn set_hidden(&self, slug: &str, hidden: bool) -> Result<Value, AdminError> {
        let _lock = self.lock_slug(slug).await;
        let org = self.org(slug).await?;
        let op = if hidden { "org hide" } else { "org unhide" };
        if org.purged || org.status == OrgStatus::Purging {
            return Err(AdminError::bad_status(&org, op, "an org that is not purging or purged"));
        }
        let event = if hidden { "hidden" } else { "unhidden" };
        self.store.change_org(slug, OrgChange::Hidden(hidden), event, self.timer.now_ms(), None).await?;
        let org = self.org(slug).await?;
        // A hidden org's names get the one 404 and lose their certificates; a shown org's names get them again.
        self.names().follow(&org).await?;
        hooked(self.hooks.on_hidden(&org).await)?;
        Ok(json!({ "org": org_view(&org) }))
    }

    /// Sets the plan of the org `slug`, with its event in the same write; with `now`, the hook `on_plan_now` for an
    /// `active` org, under the same lock of the slug.
    async fn set_plan(&self, slug: &str, plan: &str, now: bool) -> Result<Value, AdminError> {
        if !self.plans.contains(plan) {
            return Err(AdminError::new("unknown_plan", 400, format!("router.toml has no plan {plan}")));
        }
        let _lock = self.lock_slug(slug).await;
        let org = self.org(slug).await?;
        let allowed: &[OrgStatus] =
            if now { &[OrgStatus::Active] } else { &[OrgStatus::Provisioning, OrgStatus::Active, OrgStatus::Suspended] };
        if org.purged || !allowed.contains(&org.status) {
            let (op, needs) = if now { ("org plan --now", "active") } else { ("org plan", "provisioning, active or suspended") };
            return Err(AdminError::bad_status(&org, op, needs));
        }
        // `from` is the plan before: a move of `--now` whose open fails puts it back (9-3 ruling 24).
        let detail = json!({ "plan": plan, "now": now, "from": org.plan }).to_string();
        self.store.change_org(slug, OrgChange::Plan(plan.to_owned()), "plan", self.timer.now_ms(), Some(&detail)).await?;
        let org = self.org(slug).await?;
        if now {
            hooked(self.hooks.on_plan_now(&org).await)?;
        }
        let note = if now { PLAN_NOW_NOTE } else { PLAN_NOTE };
        Ok(json!({ "org": org_view(&org), "note": note }))
    }
}

/// One op `org hostname …`, with its name.
#[derive(Debug, Clone, Copy)]
enum HostnameOp<'a> {
    Add(&'a str),
    Verify(&'a str),
    Remove(&'a str),
    Primary(Option<&'a str>),
    List,
}

/// One op `org domain …`, with its domain.
#[derive(Debug, Clone, Copy)]
enum DomainOp<'a> {
    Add(&'a str),
    Verify(&'a str),
    Remove(&'a str),
    List,
}

/// The names of the orgs that follow each change of the status or of the flag `hidden` of an org: the custom host
/// names, then the mail domains.
struct Names {
    hostnames: Option<Hostnames>,
    mail_domains: Option<MailDomains>,
}

impl Names {
    /// After a change of the org `org`: its custom host names and its mail domains follow it.
    ///
    /// # Errors
    /// The failure of the store when the rows of a purged org cannot be removed: the purge stops, and the org stays
    /// `purging` for a second purge.
    async fn follow(&self, org: &OrgRow) -> Result<(), StoreError> {
        if let Some(hostnames) = &self.hostnames {
            hostnames.org_changed(org).await?;
        }
        if let Some(mail_domains) = &self.mail_domains {
            mail_domains.org_changed(org).await?;
        }
        Ok(())
    }
}

/// The held lock of one slug. Its drop frees the lock, and removes the entry of the slug when no other op holds or
/// waits for it, so the map does not grow with the slugs of refused requests.
struct SlugLock {
    locks: Arc<SlugLocks>,
    slug: String,
    guard: Option<tokio::sync::OwnedMutexGuard<()>>,
}

/// The lock of each slug that an op changes now.
type SlugLocks = Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>;

impl Drop for SlugLock {
    fn drop(&mut self) {
        // The guard holds one clone of the lock: it goes first, so the count below sees only the map and the others.
        drop(self.guard.take());
        let mut locks = self.locks.lock().unwrap_or_else(PoisonError::into_inner);
        // Each other op clones the lock under this map lock, so the count cannot grow while it is read.
        if locks.get(&self.slug).is_some_and(|lock| Arc::strong_count(lock) == 1) {
            locks.remove(&self.slug);
        }
    }
}

/// The org `slug` of `store`.
async fn org_of(store: &Store, slug: &str) -> Result<OrgRow, AdminError> {
    Ok(store.org_by_slug(slug).await?.ok_or(StoreError::UnknownOrg)?)
}

/// The error of an op whose task stopped (the router stops).
fn op_stopped(error: &tokio::task::JoinError) -> AdminError {
    AdminError::new("stopped", 503, format!("the operation stopped: {error}"))
}

/// The error of a failed hook: the change of the store stays.
fn hooked(result: Result<(), HookError>) -> Result<(), AdminError> {
    result.map_err(|error| AdminError::new("hook_failed", 500, format!("the store is changed, but the work after it failed: {error}")))
}

/// The view of an org in an answer.
fn org_view(org: &OrgRow) -> Value {
    json!({
        "id": org.id,
        "slug": org.slug,
        "status": org.status.as_str(),
        "plan": org.plan,
        "app": org.app,
        "hidden": org.hidden,
        "buildKey": org.build_key,
        "createdAt": org.created_at,
        "purged": org.purged,
    })
}

/// The view of an event in an answer.
fn event_view(event: &EventRow) -> Value {
    json!({ "id": event.id, "kind": event.kind, "at": event.at, "detail": event.detail })
}

/// Binds `<root>/control/admin.sock` and sets it to mode 0600. A socket of an earlier router is replaced; another kind
/// of file at the path is an error. `control/` is 0700 of the router's uid (ruling 3), so no other uid can reach the
/// socket before its mode is set.
///
/// # Errors
///
/// The error of the system, or [`io::ErrorKind::AlreadyExists`] for a file that is not a socket.
pub fn bind(root: &Root) -> io::Result<UnixListener> {
    let path = root.path().join(ADMIN_SOCKET);
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_socket() => std::fs::remove_file(&path)?,
        Ok(_) => return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{} is not a socket", path.display()))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let listener = UnixListener::bind(&path)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// Serves the admin socket `listener` with `admin`, with the peer check of the router's own uid. It ends only when the
/// future is dropped.
pub async fn serve(listener: UnixListener, admin: Arc<Admin>) {
    serve_with(listener, admin, nix::unistd::geteuid().as_raw()).await;
}

/// [`serve`] with another uid for the peer check: a test without root sees the refusal of a peer.
#[cfg(feature = "test-support")]
pub async fn serve_as(listener: UnixListener, admin: Arc<Admin>, own_uid: u32) {
    serve_with(listener, admin, own_uid).await;
}

/// The accept loop: at most [`MAX_CONNECTIONS`] at a time, each on its own task.
async fn serve_with(listener: UnixListener, admin: Arc<Admin>, own_uid: u32) {
    let places = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        let Ok(place) = Arc::clone(&places).acquire_owned().await else { return };
        match listener.accept().await {
            Ok((stream, _)) => {
                ferrobase_spawn::spawn(serve_connection(stream, Arc::clone(&admin), own_uid, place));
            }
            Err(error) => {
                tracing::warn!(error = %error, "the admin socket cannot accept a connection; it tries again");
                admin.timer.sleep(ACCEPT_RETRY).await;
            }
        }
    }
}

/// The sender that tells the connection that its request came whole.
type ReadSignal = Arc<Mutex<Option<oneshot::Sender<()>>>>;

/// Serves one connection: the peer check, then one request that must come whole in [`REQUEST_TIME`].
async fn serve_connection(stream: UnixStream, admin: Arc<Admin>, own_uid: u32, _place: OwnedSemaphorePermit) {
    let peer = match stream.peer_cred() {
        Ok(cred) => cred.uid(),
        Err(error) => {
            tracing::warn!(error = %error, "the admin socket cannot read the uid of a peer; it closes the connection");
            return;
        }
    };
    if !allowed(peer, own_uid) {
        tracing::warn!(peer_uid = peer, "the admin socket refuses a peer of another uid");
        return;
    }
    let (read, came) = oneshot::channel();
    let read: ReadSignal = Arc::new(Mutex::new(Some(read)));
    let timer = Arc::clone(&admin.timer);
    let service = service_fn(move |request| handle(request, Arc::clone(&admin), Arc::clone(&read)));
    let connection = http1::Builder::new().keep_alive(false).serve_connection(TokioIo::new(stream), service);
    tokio::pin!(connection);
    let limit = timer.sleep(REQUEST_TIME);
    tokio::select! {
        biased;
        _ = came => {}
        _ = &mut connection => return,
        () = limit => {
            tracing::warn!("a request to the admin socket did not come whole in 30 s; the connection closes");
            return;
        }
    }
    // The request came whole: the op runs with no limit of time, and the answer goes.
    let _ = connection.await;
}

/// Tells the connection that its request came whole (or was refused before its body).
fn came_whole(read: &ReadSignal) {
    if let Some(sender) = read.lock().unwrap_or_else(PoisonError::into_inner).take() {
        let _ = sender.send(());
    }
}

/// The answer of the error `error`.
fn failure(error: &AdminError) -> Response<Full<Bytes>> {
    let answer =
        AdminAnswer { ok: false, result: None, error: Some(AdminFailure { code: error.code.to_owned(), message: error.message.clone() }) };
    json_response(StatusCode::from_u16(error.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), &answer)
}

/// An answer with the JSON of `answer`.
fn json_response(status: StatusCode, answer: &AdminAnswer) -> Response<Full<Bytes>> {
    let body = serde_json::to_vec(answer).unwrap_or_else(|_| br#"{"ok":false}"#.to_vec());
    let mut response = Response::new(Full::new(Bytes::from(body)));
    *response.status_mut() = status;
    response.headers_mut().insert(CONTENT_TYPE, hyper::header::HeaderValue::from_static("application/json"));
    response
}

/// One request: `POST /admin` with an [`AdminOp`] of at most [`MAX_BODY`] bytes.
async fn handle(request: Request<Incoming>, admin: Arc<Admin>, read: ReadSignal) -> Result<Response<Full<Bytes>>, Infallible> {
    admin.heads.send_modify(|count| *count += 1);
    if request.method() != Method::POST || request.uri().path() != ADMIN_PATH {
        came_whole(&read);
        return Ok(failure(&AdminError::new("not_found", 404, "the admin socket has only POST /admin")));
    }
    let too_large = AdminError::new("too_large", 413, format!("the body is larger than {MAX_BODY} bytes"));
    // A length that does not fit `usize` is left to `Limited`, which refuses it at the first byte past the limit.
    let length = request.headers().get(CONTENT_LENGTH).and_then(|value| value.to_str().ok()).and_then(|text| text.parse::<usize>().ok());
    if length.is_some_and(|length| length > MAX_BODY) {
        came_whole(&read);
        return Ok(failure(&too_large));
    }
    let body = Limited::new(request.into_body(), MAX_BODY).collect().await;
    came_whole(&read);
    let body = match body {
        Ok(body) => body.to_bytes(),
        Err(error) if error.is::<LengthLimitError>() => return Ok(failure(&too_large)),
        Err(_) => return Ok(failure(&AdminError::new("invalid_request", 400, "the body did not come whole"))),
    };
    let op: AdminOp = match ferrobase_json::from_slice(&body) {
        Ok(op) => op,
        Err(error) => {
            // The text of serde names a field, a variant or a type, and the place; the body holds no secret.
            let text = error.to_string();
            let text = text.split(" at line").next().unwrap_or_default();
            return Ok(failure(&AdminError::new("invalid_request", 400, format!("the body is not an admin op: {text}"))));
        }
    };
    // The op runs on its own task: a client that goes away does not cut an op between its change and its hook.
    let ran = ferrobase_spawn::spawn(async move { admin.run(op).await }).await;
    Ok(match ran {
        Ok(Ok(result)) => json_response(StatusCode::OK, &AdminAnswer { ok: true, result: Some(result), error: None }),
        Ok(Err(error)) => failure(&error),
        Err(_) => failure(&AdminError::new("internal", 500, "the op stopped with no answer")),
    })
}

/// An error of the CLI's call to the admin socket.
#[derive(Debug, thiserror::Error)]
pub enum CallError {
    /// The socket cannot be reached.
    #[error("cannot reach the router at {path}: {source}")]
    Connect {
        /// The socket.
        path: PathBuf,
        /// The error of the system.
        source: io::Error,
    },
    /// The router closed the connection with no answer (a refused peer, or a request that came too slowly).
    #[error("the router closed the connection with no answer: {0}")]
    Closed(hyper::Error),
    /// The answer is not an [`AdminAnswer`], or is too large.
    #[error("the answer of the router is not valid: {0}")]
    BadAnswer(String),
}

/// Sends `op` to the admin socket of the router of `root` and gives its answer: the client of the CLI.
///
/// # Errors
///
/// A [`CallError`].
pub async fn call(root: &Path, op: &AdminOp) -> Result<AdminAnswer, CallError> {
    let path = root.join(ADMIN_SOCKET);
    let stream = UnixStream::connect(&path).await.map_err(|source| CallError::Connect { path, source })?;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await.map_err(CallError::Closed)?;
    let driver = ferrobase_spawn::spawn(connection);
    let body = serde_json::to_vec(op).map_err(|error| CallError::BadAnswer(error.to_string()))?;
    let request = Request::post(ADMIN_PATH)
        .header(HOST, "localhost")
        .header(CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(body)))
        .map_err(|error| CallError::BadAnswer(error.to_string()))?;
    let answered = sender.send_request(request).await;
    let result = match answered {
        Ok(response) => match Limited::new(response.into_body(), MAX_ANSWER).collect().await {
            Ok(body) => {
                ferrobase_json::from_slice::<AdminAnswer>(&body.to_bytes()).map_err(|error| CallError::BadAnswer(error.to_string()))
            }
            Err(error) => Err(CallError::BadAnswer(error.to_string())),
        },
        Err(error) => Err(CallError::Closed(error)),
    };
    driver.abort();
    result
}
