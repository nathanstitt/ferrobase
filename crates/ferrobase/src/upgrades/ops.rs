//! The real [`UpgradeOps`]: the system path of the package operations ([`Operations::run_system`]) and the package rows
//! of the database. No call gives a permission for data loss or a grant.
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use ferrobase_data::Database;
use serde_json::Value;

use ferrobase_packages::npm::git::{Committish, Selector};

use super::attempt::{BoxFuture, Candidate, Expected, GitCandidate, OpEnd, OpsError, UpgradeOps};
use crate::operation::live::{Operations, SystemRequest, TaskEnd};
use crate::operation::npm::{GitSource, git_of, is_operator_git, is_operator_npm};
use crate::operation::request::OpKind;

/// The package operations of `serve` for the automatic upgrades.
pub(crate) struct OperationsOps(Arc<Inner>);

struct Inner {
    operations: Arc<Operations>,
    database: Arc<Database>,
    /// The end signals of the operations that this value started, by id, until their wait takes them.
    ends: Mutex<BTreeMap<String, TaskEnd>>,
}

impl OperationsOps {
    pub(crate) fn new(operations: Arc<Operations>, database: Arc<Database>) -> OperationsOps {
        OperationsOps(Arc::new(Inner { operations, database, ends: Mutex::default() }))
    }

    fn call<T: Send + 'static, F>(&self, work: impl FnOnce(Arc<Inner>) -> F) -> BoxFuture<Result<T, OpsError>>
    where
        F: Future<Output = Result<T, OpsError>> + Send + 'static,
    {
        Box::pin(work(Arc::clone(&self.0)))
    }
}

fn error(code: &str) -> OpsError {
    OpsError { code: code.to_string() }
}

impl Inner {
    /// The answer of the system path, and the end signal of a started operation. A refusal of the plan is an error.
    async fn system(&self, kind: OpKind, request: SystemRequest) -> Result<(Value, Option<TaskEnd>), OpsError> {
        let (answer, task_end) = self.operations.run_system(kind, request).await.map_err(|refused| error(refused.code))?;
        match answer["refused"]["code"].as_str() {
            Some(code) => Err(error(code)),
            None => Ok((answer, task_end)),
        }
    }

    /// Starts an operation and keeps its end signal. Gives its id.
    async fn start(&self, kind: OpKind, request: SystemRequest) -> Result<String, OpsError> {
        let (answer, task_end) = self.system(kind, request).await?;
        let (Some(id), Some(task_end)) = (answer["operation"].as_str(), task_end) else { return Err(error("server_error")) };
        self.ends.lock().unwrap_or_else(PoisonError::into_inner).insert(id.to_string(), task_end);
        Ok(id.to_string())
    }
}

fn request(specs: Vec<String>, dry_run: bool, expect_from: BTreeMap<String, Expected>) -> SystemRequest {
    SystemRequest { specs, dry_run, keep_range: true, expect_from }
}

/// What an attempt needs of the stored ref of a package from git (U3). The stored text alone tells a branch from a tag
/// only in the full form `refs/tags/<tag>`: each other ref can be a branch, so it counts as one that moves. A ref that
/// does not parse neither moves nor is `semver:`: the attempt leaves it out with its own reason.
fn git_candidate(source: &GitSource) -> GitCandidate {
    let selector = match &source.committish {
        None => Some(Selector::Default),
        Some(text) => Committish::parse(text).ok().map(|committish| committish.selector),
    };
    let (semver, moving) = match &selector {
        Some(Selector::Semver(_)) => (true, false),
        Some(Selector::Default) => (false, true),
        Some(Selector::Ref(name)) => (false, !name.starts_with("refs/tags/")),
        Some(Selector::Sha(_)) | None => (false, false),
    };
    GitCandidate { semver, moving, unparsable: selector.is_none(), sha: source.sha.clone() }
}

/// The commit that `plan` picks for each operator package from git, by package name.
fn planned_shas(plan: &Value) -> BTreeMap<String, String> {
    let packages = plan["npm"]["packages"].as_array().map_or(&[][..], Vec::as_slice);
    packages.iter().filter_map(|one| Some((one["package"].as_str()?.to_string(), one["git"]["sha"].as_str()?.to_string()))).collect()
}

/// A downgrade takes an exact version with no `=`: `<name>@<version>`. A way back of git (`<name>@<sha>`) stays as it is.
fn exact(specs: &[String]) -> Vec<String> {
    specs.iter().map(|spec| spec.replacen("@=", "@", 1)).collect()
}

impl UpgradeOps for OperationsOps {
    fn candidates(&self) -> BoxFuture<Result<Vec<Candidate>, OpsError>> {
        self.call(|inner| async move {
            let database = Arc::clone(&inner.database);
            let read = ferrobase_log::spawn_blocking(move || database.package_rows()).await;
            let rows = read.map_err(|_| error("storage"))?.map_err(|failed| {
                tracing::error!(event = "auto_upgrade_read_failed", error = %failed, "auto_upgrade_read_failed");
                error("storage")
            })?;
            let operator = rows.into_iter().filter(|row| is_operator_npm(row) || is_operator_git(row));
            Ok(operator
                .map(|row| {
                    let git = git_of(&row).map(|source| git_candidate(&source));
                    Candidate { name: row.name, version: row.version, git }
                })
                .collect())
        })
    }

    fn dry_upgrade(&self, name: &str) -> BoxFuture<Result<Option<String>, OpsError>> {
        let name = name.to_string();
        self.call(|inner| async move {
            // A bare name takes the newest version of the stored range.
            let asked = SystemRequest { specs: vec![name.clone()], dry_run: true, keep_range: false, expect_from: BTreeMap::new() };
            let (answer, _) = inner.system(OpKind::Upgrade, asked).await?;
            let packages = answer["plan"]["npm"]["packages"].as_array();
            let planned = packages.and_then(|packages| packages.iter().find(|one| one["package"].as_str() == Some(name.as_str())));
            Ok(planned.and_then(|one| one["version"].as_str()).map(str::to_string))
        })
    }

    fn dry_set(&self, specs: &[String]) -> BoxFuture<Result<BTreeMap<String, String>, OpsError>> {
        let specs = specs.to_vec();
        self.call(|inner| async move {
            let (answer, _) = inner.system(OpKind::Upgrade, request(specs, true, BTreeMap::new())).await?;
            // A dry run shows a missing grant in its plan and does not refuse it.
            let grants = answer["plan"]["grants"].as_array();
            if grants.is_some_and(|lines| lines.iter().any(|line| line["state"] == "missing")) {
                return Err(error("grant_missing"));
            }
            Ok(planned_shas(&answer["plan"]))
        })
    }

    fn run_set(&self, specs: &[String], expect: BTreeMap<String, Expected>) -> BoxFuture<Result<String, OpsError>> {
        let specs = specs.to_vec();
        self.call(|inner| async move { inner.start(OpKind::Upgrade, request(specs, false, expect)).await })
    }

    fn wait_end(&self, op: &str) -> BoxFuture<Result<OpEnd, OpsError>> {
        let op = op.to_string();
        self.call(|inner| async move {
            let task_end = inner.ends.lock().unwrap_or_else(PoisonError::into_inner).remove(&op);
            let Some(task_end) = task_end else { return Err(error("operation_unknown")) };
            let row = inner.operations.wait_end(&op, task_end).await.map_err(|failed| error(failed.code))?;
            let text = |value: Option<&Value>, key: &str| value.and_then(|value| value[key].as_str()).map(str::to_string);
            Ok(OpEnd { state: row.state, code: text(row.error.as_ref(), "code"), backup_set: text(row.backup.as_ref(), "set") })
        })
    }

    fn dry_downgrade(&self, specs: &[String]) -> BoxFuture<Result<(), OpsError>> {
        let specs = exact(specs);
        self.call(|inner| async move {
            inner.system(OpKind::Downgrade, request(specs, true, BTreeMap::new())).await?;
            Ok(())
        })
    }

    fn run_downgrade(&self, specs: &[String]) -> BoxFuture<Result<String, OpsError>> {
        let specs = exact(specs);
        self.call(|inner| async move { inner.start(OpKind::Downgrade, request(specs, false, BTreeMap::new())).await })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "1111111111111111111111111111111111111111";

    fn kind_of(committish: Option<&str>) -> (bool, bool, bool) {
        let source = GitSource {
            spec: "github:acme/crm".to_string(),
            committish: committish.map(str::to_string),
            path: None,
            sha: SHA.to_string(),
            integrity: "ftree-sha512-x".to_string(),
            trusted: true,
        };
        let candidate = git_candidate(&source);
        assert_eq!(candidate.sha, SHA);
        (candidate.semver, candidate.moving, candidate.unparsable)
    }

    /// `(semver, moving, unparsable)` of each stored ref: only `refs/tags/` tells a tag from a branch.
    #[test]
    fn the_stored_ref_gives_the_kind_of_a_candidate() {
        let cases = [
            (None, (false, true, false)),
            (Some("main"), (false, true, false)),
            (Some("refs/heads/main"), (false, true, false)),
            (Some("v1.0.0"), (false, true, false)),
            (Some("refs/tags/v1.0.0"), (false, false, false)),
            (Some(SHA), (false, false, false)),
            (Some("semver:^1"), (true, false, false)),
            (Some("semver:not a range"), (false, false, true)),
            (Some("a..b"), (false, false, true)),
        ];
        for (committish, expected) in cases {
            assert_eq!(kind_of(committish), expected, "{committish:?}");
        }
    }

    #[test]
    fn a_way_back_of_git_keeps_its_commit() {
        assert_eq!(exact(&["a@=1.0.0".to_string(), format!("crm@{SHA}")]), ["a@1.0.0".to_string(), format!("crm@{SHA}")]);
    }
}
