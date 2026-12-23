//! The reload of `serve` on `SIGHUP` (docs/specs/2026-12-06-js-runtime-3-design.md, section 7.6; plan 2, Task 7 and
//! decision E6): the next build (a build of the app again, or the prebuilt directory read again), its schema version,
//! the swap of the pool, and the web files, which the last step of the swap replaces.
//!
//! One reload runs at a time. A request while a reload runs is kept as one pending reload; more requests in that time
//! join it. So a burst of signals costs at most two builds, and the last one reads the app as it is at its start.
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use ferrobase_js::Bundle;
use ferrobase_sync::server::Hub;

use crate::app::App;
use crate::live::Live;
use crate::operation::live::Operations;
use crate::server_ops::{HOLDER_RELOAD, OneRun};
use crate::static_files::{Site, StaticSite};

/// A future of a reload step.
pub(crate) type StepFuture = Pin<Box<dyn Future<Output = Result<Candidate, Refusal>> + Send>>;

/// A verified build that can replace the running one.
pub(crate) struct Candidate {
    /// The build id of its manifest.
    pub(crate) build_id: String,
    /// The client build id of its manifest: the hub compares it with the `build` of a web `hello` (ruling 21 of plan 4c).
    pub(crate) client_build_id: String,
    /// The schema version of the app of the build (the function of the start).
    pub(crate) schema_version: String,
    /// Its web files.
    pub(crate) site: Arc<StaticSite>,
    /// Its server bundle.
    pub(crate) server: Bundle,
    /// The directory of a build of a reload. The reloader gives it to the site (`StaticSite::own_dir`): the drop of
    /// the site deletes it.
    pub(crate) dir: Option<PathBuf>,
    /// The app of the build, with the manifests of the directories: the live generation keeps it, and the reload records
    /// the rows of its app packages. `None` for a source that has no app (a test).
    pub(crate) app: Option<Arc<App>>,
}

/// Why a reload changed nothing: a stable code and a text.
#[derive(Debug)]
pub(crate) struct Refusal {
    pub(crate) code: &'static str,
    pub(crate) detail: String,
}

impl Refusal {
    fn new(code: &'static str, error: &anyhow::Error) -> Refusal {
        Refusal { code, detail: format!("{error:#}") }
    }
}

/// How the reloader gets the next build.
pub(crate) trait Source: Send + Sync {
    /// The next build, verified.
    fn next(&self) -> StepFuture;
}

/// What a reload replaces: the pool, and with its last step the web files.
pub(crate) trait Target: Send + Sync {
    /// Makes `candidate` serve. It blocks (the loads of the runtimes). Nothing changes when it fails.
    ///
    /// # Errors
    ///
    /// The bundle of the candidate is refused.
    fn install(&self, candidate: Candidate) -> Result<(), Refusal>;
}

/// The result of one reload.
#[derive(Debug, PartialEq)]
pub(crate) enum ReloadOutcome {
    /// The build serves now.
    Reloaded { build_id: String },
    /// Nothing changed; the code of the refusal.
    Refused { code: &'static str },
    /// The build had another base set or schema, and the reload ran its change as a `base_set` operation (Task 13 of plan
    /// 4c); the end state of the operation.
    Operated { state: &'static str },
}

/// The requests of the reloader, behind its lock.
#[derive(Default)]
struct Requests {
    running: bool,
    pending: bool,
}

/// What a reload needs: how to get the next build, and what to replace.
pub(crate) struct Reloader {
    source: Box<dyn Source>,
    target: Arc<dyn Target>,
    /// The schema version of the running server: a build with another one is refused (`schema_changed`).
    schema_version: String,
    /// The live generation of `serve`: its schema version wins over `schema_version` (an operation changes it).
    live: Option<Weak<Live>>,
    /// The one-run mutex of `serve`: a reload waits for an operation and a seed run (ruling 50 of plan 4c).
    one_run: Option<OneRun>,
    /// The package operations of `serve` from the app source: a build with another base set or schema becomes a
    /// `base_set` operation. `None` for `serve --prebuilt`, which refuses such a build (`base_set_changed`).
    operations: Option<Weak<Operations>>,
    requests: Mutex<Requests>,
    /// True while no reload runs or waits, for a test.
    idle: tokio::sync::watch::Sender<bool>,
    /// One counter for the start and the end of each reload: the log shows that no two reloads overlap.
    seq: AtomicU64,
}

impl Reloader {
    pub(crate) fn new(source: Box<dyn Source>, target: Arc<dyn Target>, schema_version: String) -> Reloader {
        Reloader {
            source,
            target,
            schema_version,
            live: None,
            one_run: None,
            operations: None,
            requests: Mutex::new(Requests::default()),
            idle: tokio::sync::watch::Sender::new(true),
            seq: AtomicU64::new(0),
        }
    }

    /// The reloader of `serve`: the schema version is the one of the live generation `live`, and each reload takes the
    /// one-run mutex `one_run` (it waits; ruling 50 of plan 4c).
    pub(crate) fn with_live(mut self, live: Weak<Live>, one_run: OneRun) -> Reloader {
        self.live = Some(live);
        self.one_run = Some(one_run);
        self
    }

    /// A reload whose build has another base set or schema runs the change as a `base_set` operation of `operations`
    /// (actor `sighup`; Task 13 of plan 4c), with the one-run mutex that the reload took.
    pub(crate) fn with_operations(mut self, operations: Weak<Operations>) -> Reloader {
        self.operations = Some(operations);
        self
    }

    /// The schema version that a build must have.
    fn schema_version(&self) -> String {
        match self.live.as_ref().and_then(Weak::upgrade) {
            Some(live) => live.current().schema_version.clone(),
            None => self.schema_version.clone(),
        }
    }

    /// Runs one reload: build or read, verify, compare the schema version, load, replace. Logs `reloaded` (info),
    /// `reload_failed` (error), `schema_changed` (error), `base_set_changed` (error) or `peers_changed` (error), each with `started_seq` and `ended_seq`.
    pub(crate) async fn reload(&self) -> ReloadOutcome {
        // An operation or a seed run ends first; the reload then reads the generation that it left.
        let mut one_run = match &self.one_run {
            Some(one_run) => Some(one_run.take(HOLDER_RELOAD).await),
            None => None,
        };
        let started_seq = self.seq.fetch_add(1, Ordering::SeqCst);
        let result = match self.source.next().await {
            Err(refusal) => Err(refusal),
            Ok(mut candidate) => {
                // The site of the build owns its directory: the directory goes with the last holder of the site — the
                // candidate when the reload is refused, or the last request that serves from it after a later reload
                // replaced it (review 7 of 3a, item 4).
                if let Some(dir) = candidate.dir.take() {
                    candidate.site.own_dir(dir);
                }
                let running = self.schema_version();
                if candidate.schema_version == running {
                    let build_id = candidate.build_id.clone();
                    let target = self.target.clone();
                    match ferrobase_log::spawn_blocking(move || target.install(candidate)).await {
                        Ok(installed) => installed.map(|()| build_id),
                        Err(error) => Err(Refusal { code: "install", detail: format!("the swap did not end: {error}") }),
                    }
                } else {
                    let detail = format!(
                        "the build has the schema version {}, and the running server has {running}: a schema change needs a start with its migrations",
                        candidate.schema_version
                    );
                    Err(Refusal { code: "schema_changed", detail })
                }
            }
        };
        // A build with another base set or schema: its change runs as a `base_set` operation, which holds the one-run mutex
        // of this reload to its end (Task 13 of plan 4c). `serve --prebuilt` has no operations and refuses it as before.
        if let Err(refusal) = &result
            && matches!(refusal.code, "base_set_changed" | "schema_changed")
            && let Some(operations) = self.operations.as_ref().and_then(Weak::upgrade)
            && let Some(guard) = one_run.take()
        {
            tracing::info!(event = "reload_base_set", code = refusal.code, detail = %refusal.detail, "the reload runs the change of the set as an operation");
            let ended = operations.base_set(guard).await;
            let ended_seq = self.seq.fetch_add(1, Ordering::SeqCst);
            return match ended {
                Ok((id, state)) => {
                    let state = state.as_str();
                    tracing::info!(event = "reload_operation", operation = %id, state, started_seq, ended_seq, "reload_operation: the change of the set ran as an operation");
                    ReloadOutcome::Operated { state }
                }
                Err(refused) => {
                    tracing::error!(event = "base_set_refused", code = %refused.code, detail = %refused, started_seq, ended_seq, "base_set_refused: the reload is refused; the running build serves");
                    ReloadOutcome::Refused { code: "base_set_refused" }
                }
            };
        }
        drop(one_run);
        let ended_seq = self.seq.fetch_add(1, Ordering::SeqCst);
        match result {
            Ok(build_id) => {
                tracing::info!(event = "reloaded", build_id = %build_id, started_seq, ended_seq, "reloaded: a new build serves");
                ReloadOutcome::Reloaded { build_id }
            }
            Err(Refusal { code: "schema_changed", detail }) => {
                tracing::error!(event = "schema_changed", code = "schema_changed", detail = %detail, started_seq, ended_seq, "schema_changed: the reload is refused; the running build serves");
                ReloadOutcome::Refused { code: "schema_changed" }
            }
            Err(Refusal { code: "base_set_changed", detail }) => {
                tracing::error!(event = "base_set_changed", code = "base_set_changed", detail = %detail, started_seq, ended_seq, "base_set_changed: the reload is refused; the running build serves");
                ReloadOutcome::Refused { code: "base_set_changed" }
            }
            Err(Refusal { code: "peers_changed", detail }) => {
                tracing::error!(event = "peers_changed", code = "peers_changed", detail = %detail, started_seq, ended_seq, "peers_changed: the reload is refused; the running build serves");
                ReloadOutcome::Refused { code: "peers_changed" }
            }
            Err(Refusal { code, detail }) => {
                tracing::error!(event = "reload_failed", code, detail = %detail, started_seq, ended_seq, "reload_failed: the running build serves");
                ReloadOutcome::Refused { code }
            }
        }
    }

    /// Asks for a reload. While one runs, at most one more is kept (E6); it runs when the running one ends.
    pub(crate) fn request(self: &Arc<Self>) {
        let start = {
            let mut requests = self.requests.lock().unwrap_or_else(PoisonError::into_inner);
            if requests.running {
                requests.pending = true;
                false
            } else {
                requests.running = true;
                self.idle.send_replace(false);
                true
            }
        };
        tracing::info!(event = "reload_requested", joined = !start, "reload_requested: SIGHUP");
        if !start {
            return;
        }
        let this = self.clone();
        // The reload keeps the span and the dispatch of the caller.
        ferrobase_log::spawn(async move {
            loop {
                this.reload().await;
                let mut requests = this.requests.lock().unwrap_or_else(PoisonError::into_inner);
                if requests.pending {
                    requests.pending = false;
                    continue;
                }
                requests.running = false;
                this.idle.send_replace(true);
                break;
            }
        });
    }

    /// Resolves when no reload runs or waits.
    #[cfg(test)]
    async fn idle(&self) {
        let mut idle = self.idle.subscribe();
        let _ = idle.wait_for(|idle| *idle).await;
    }
}

/// Deletes the directory of a reload build that no longer serves. A failure is a `warn` event.
fn remove_dir(dir: Option<&PathBuf>) {
    if let Some(dir) = dir
        && let Err(error) = std::fs::remove_dir_all(dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(dir = %dir.display(), error = %error, "the directory of an old reload build was not deleted");
    }
}

/// The next build of `serve`: the app built again into a new directory under `<data>/build/reloads`, or the prebuilt
/// directory read again.
pub(crate) struct ServeSource {
    pub(crate) app_dir: PathBuf,
    pub(crate) data: PathBuf,
    pub(crate) prebuilt: Option<PathBuf>,
    pub(crate) source_maps: bool,
    /// The live generation (fact C30): its migration ledger (no migration runs in a reload), its base set ([`base_set_of`]:
    /// a reload does not load another one), its declared settings and secrets ([`setting_keys_of`]: the start or the last
    /// operation gave auth the secret keys, so a reload cannot take other declarations) and its operator rows (ruling 50 of
    /// plan 4c: the candidate loads the same operator packages).
    pub(crate) live: Weak<Live>,
    /// The available Rust packages of the running server: the candidate loads with the same value, so that the base sets
    /// compare.
    pub(crate) rust: ferrobase_packages::rust_package::RustPackages,
    /// The number of the last reload build.
    pub(crate) builds: AtomicU64,
    /// The start-time settings of auth (1c): the manager roles of the core rules, and the policy of the HTML answers of
    /// the new site (its inline scripts can differ).
    pub(crate) auth: ferrobase_auth::settings::AuthSettings,
    /// The public values of the build of the start ([`crate::public_env`]): a reload builds with the same ones.
    pub(crate) public_env: ferrobase_build::BuildEnv,
}

/// The name and the version of each package of the base set of `app`, in the order of the base set.
pub(crate) fn base_set_of(app: &App) -> Vec<(String, String)> {
    app.packages.iter().map(|package| (package.name.to_string(), package.manifest.version.clone())).collect()
}

/// The declared settings (key and type) and secrets (key) of one package. A description or a default is not part of it:
/// a change of either does not change what auth and `config.get` know.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeclaredKeys {
    config: Vec<(String, ferrobase_packages::manifest::ConfigType)>,
    secrets: Vec<String>,
}

/// The name of each package and its declared keys, in the order of the base set.
pub(crate) fn setting_keys_of(app: &App) -> Vec<(String, DeclaredKeys)> {
    app.packages
        .iter()
        .map(|package| {
            let config = package.manifest.config.iter().map(|(key, declared)| (key.clone(), declared.key_type)).collect();
            let secrets = package.manifest.secrets.keys().cloned().collect();
            (package.name.to_string(), DeclaredKeys { config, secrets })
        })
        .collect()
}

impl ServeSource {
    async fn candidate(&self) -> Result<Candidate, Refusal> {
        let current = self
            .live
            .upgrade()
            .map(|live| live.current())
            .ok_or_else(|| Refusal { code: "stopping", detail: "the server is stopping".to_string() })?;
        let app = App::load_in(&self.app_dir, &self.data, &self.auth.manager_roles, self.rust.clone(), &current.operator)
            .await
            .map_err(|error| Refusal::new("app", &error))?;
        app.check_session_grants(&self.auth).map_err(|detail| Refusal { code: "grant_invalid", detail })?;
        let base_set = base_set_of(&app);
        if base_set != current.base_set {
            let detail = format!(
                "the base set of the build is {base_set:?}, and the running server has {:?}: a change of the packages or of their versions needs a start",
                current.base_set
            );
            return Err(Refusal { code: "base_set_changed", detail });
        }
        if setting_keys_of(&app) != current.setting_keys {
            let detail = "a package declares other settings or secrets than at the start: a change of them needs a start".to_string();
            return Err(Refusal { code: "base_set_changed", detail });
        }
        let schema_version = crate::schema_version::schema_version(&app.compiled, &current.ledger);
        // Another schema version is refused before the build (M6 of the review of Task 13): with the app source, the
        // reload then runs the change as an operation, whose step 3 is the one build.
        if schema_version != current.schema_version {
            let detail = format!(
                "the build has the schema version {schema_version}, and the running server has {}: a schema change needs its migrations",
                current.schema_version
            );
            return Err(Refusal { code: "schema_changed", detail });
        }
        drop(current);
        let (loaded, dir) = match &self.prebuilt {
            Some(dir) => (crate::load_build(dir, &self.auth, &app).await.map_err(|error| Refusal::new("verify", &error))?, None),
            None => {
                if let crate::types_command::ServeTypes::NotWritten(error) = crate::types_command::write_types_for_serve(&app) {
                    tracing::warn!("the generated types of the server code could not be written ({error:#})");
                }
                let number = self.builds.fetch_add(1, Ordering::SeqCst) + 1;
                let out = self.data.join("build").join("reloads").join(number.to_string());
                let maps = if self.source_maps { ferrobase_build::SourceMaps::Served } else { ferrobase_build::SourceMaps::None };
                let fields_modules = crate::types_command::fields_modules(&app).map_err(|error| Refusal::new("app", &error))?;
                // The cache of the start: the reload build reads and writes it, as the build of the start does.
                let cache = self.data.join("cache");
                if let Err(error) = crate::build_web(&app, fields_modules, &out, false, maps, cache, self.public_env.clone()).await {
                    remove_dir(Some(&out));
                    return Err(Refusal::new("build", &error));
                }
                match crate::load_build(&out, &self.auth, &app).await {
                    Ok(loaded) => (loaded, Some(out)),
                    Err(error) => {
                        remove_dir(Some(&out));
                        return Err(Refusal::new("verify", &error));
                    }
                }
            }
        };
        let crate::LoadedBuild { site, build_id, client_build_id, server } = loaded;
        Ok(Candidate { build_id, client_build_id, schema_version, site, server, dir, app: Some(Arc::new(app)) })
    }
}

impl Source for Arc<ServeSource> {
    fn next(&self) -> StepFuture {
        let this = self.clone();
        Box::pin(async move { this.candidate().await })
    }
}

/// What a reload of `serve` replaces: the code of the pool of the live generation (it has no pool of its own), the
/// generation itself, the web files, and the generation of the hub.
pub(crate) struct ServeTarget {
    pub(crate) live: Weak<Live>,
    pub(crate) site: Arc<Site>,
    pub(crate) hub: Weak<Hub>,
    /// The rows of the app packages (their grants) that a reload records.
    pub(crate) database: Weak<ferrobase_data::Database>,
    /// The auth service: a reload sets the packages with `sessions` in force (R19).
    pub(crate) auth: Weak<ferrobase_auth::Auth>,
}

impl ServeTarget {
    /// Writes the rows of the app packages that the reload changed (the grants that their manifests ask, plan 4f), as a start
    /// does. The code serves already, so a failure is shown and does not undo the reload.
    fn record_app_rows(&self, app: Option<&App>) {
        let (Some(app), Some(database)) = (app, self.database.upgrade()) else { return };
        let written = crate::backend::app_rows(app)
            .map_err(|error| format!("{error:#}"))
            .and_then(|rows| database.record_packages(rows).map_err(|error| error.to_string()));
        match written {
            Ok(changed) if changed.is_empty() => {}
            Ok(changed) => tracing::info!(packages = %changed.join(", "), "packages_recorded"),
            Err(error) => {
                tracing::warn!(event = "reload_record_failed", %error, "reload_record_failed: the rows of the app packages were not written");
            }
        }
    }
}

impl ServeTarget {
    /// R19: the packages of the reloaded app with `sessions` in force become the set of the auth service, and the live
    /// sessions of each other package end (a manifest that dropped `sessions`). The code serves already, so a failure is
    /// shown and does not undo the reload; the next start ends the sessions.
    fn set_session_packages(&self, app: Option<&App>) {
        let (Some(app), Some(auth)) = (app, self.auth.upgrade()) else { return };
        if let Err(error) = auth.set_session_packages(&app.session_packages()) {
            tracing::error!(event = "package_sessions_not_ended", error = %error.message, "package_sessions_not_ended: the reload serves; the next start ends the sessions");
        }
    }
}

impl Target for ServeTarget {
    fn install(&self, candidate: Candidate) -> Result<(), Refusal> {
        let stopping = || Refusal { code: "stopping", detail: "the server is stopping".to_string() };
        let (live, hub) = (self.live.upgrade().ok_or_else(stopping)?, self.hub.upgrade().ok_or_else(stopping)?);
        let Candidate { site, server, build_id, client_build_id, app, .. } = candidate;
        let current = live.current();
        let mut generation = current.reloaded(build_id, client_build_id.clone());
        // The generation keeps the app and the bundle that the pool serves (the manifests of the directories, so that a
        // later grant change computes the grant in force from them: M1 of the final review of plan 4f). The seed and the
        // migrations stay those of the start: `reloaded` still stops a seed run.
        if let Some(app) = &app {
            generation.inputs = Arc::new(generation.inputs.with_grants((**app).clone(), server.clone()));
            // The help files of the new build: a reload keeps the settings, but a topic can name another condition. The
            // install runs on a blocking thread, so it reads the files here.
            generation.help_values = Arc::new(crate::help_values::help_values_now(app, &generation.inputs.package_config));
        }
        let next = Arc::new(generation);
        // The web files and the generation change in the last step of the swap, under the lock of the current generation of
        // the pool: no new call runs the new code while the old files serve, and the reverse.
        current
            .pool
            .swap_then(server, || {
                self.site.replace(site);
                live.replace(next);
            })
            .map_err(|error| Refusal { code: error.code(), detail: format!("the server code of the build was refused: {error}") })?;
        // A reload keeps the schema; a socket closes only when a field of its `hello` is stale now (ruling 19 of plan 4c).
        hub.set_generation(current.schema_version.clone(), client_build_id);
        hub.close_stale();
        self.record_app_rows(app.as_deref());
        self.set_session_packages(app.as_deref());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    /// A source whose first call waits at a gate; each call is counted and refused with the code `test`.
    struct Gated {
        calls: Arc<AtomicUsize>,
        entered: std::sync::mpsc::Sender<usize>,
        gate: Arc<tokio::sync::Semaphore>,
    }

    impl Source for Gated {
        fn next(&self) -> StepFuture {
            let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            let (entered, gate) = (self.entered.clone(), self.gate.clone());
            Box::pin(async move {
                let _ = entered.send(call);
                if call == 1 {
                    let _ = gate.acquire().await;
                }
                Err(Refusal { code: "test", detail: String::new() })
            })
        }
    }

    struct NoTarget;

    impl Target for NoTarget {
        fn install(&self, _candidate: Candidate) -> Result<(), Refusal> {
            Err(Refusal { code: "test", detail: String::new() })
        }
    }

    /// Each call gives a build in a new directory `<root>/<n>`, with no files.
    struct Dirs {
        root: PathBuf,
        calls: AtomicUsize,
    }

    impl Source for Arc<Dirs> {
        fn next(&self) -> StepFuture {
            let number = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            let dir = self.root.join(number.to_string());
            Box::pin(async move {
                std::fs::create_dir_all(&dir).unwrap();
                let server = Bundle::single(ferrobase_data::PackageName::builtin(), "", None, number.to_string());
                Ok(Candidate {
                    build_id: number.to_string(),
                    client_build_id: String::new(),
                    schema_version: "v".to_string(),
                    site: Arc::new(StaticSite::empty()),
                    server,
                    dir: Some(dir),
                    app: None,
                })
            })
        }
    }

    /// The web files of a reload, with no pool.
    struct SiteOnly(Arc<Site>);

    impl Target for SiteOnly {
        fn install(&self, candidate: Candidate) -> Result<(), Refusal> {
            self.0.replace(candidate.site);
            Ok(())
        }
    }

    /// Review 7 of 3a, item 4: the directory of a reload build that no longer serves is deleted only when no request
    /// holds its site. Red before the fix: the second reload deleted the first directory while a request held its
    /// site. Mutation: the reloader deletes the directory of the build before at once → the same red.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_reload_directory_stays_while_a_request_holds_its_site() {
        let root = ferrobase_testlog::private_tempdir();
        let source = Arc::new(Dirs { root: root.path().to_path_buf(), calls: AtomicUsize::new(0) });
        let site = Arc::new(Site::new(Arc::new(StaticSite::empty())));
        let reloader = Reloader::new(Box::new(source), Arc::new(SiteOnly(site.clone())), "v".to_string());
        assert_eq!(reloader.reload().await, ReloadOutcome::Reloaded { build_id: "1".to_string() });
        let request = site.current();
        assert_eq!(reloader.reload().await, ReloadOutcome::Reloaded { build_id: "2".to_string() });
        assert!(root.path().join("1").is_dir(), "the directory of the site that a request holds was deleted");
        drop(request);
        assert!(!root.path().join("1").exists(), "the directory of a site that nothing holds was kept");
        assert!(root.path().join("2").is_dir(), "the directory of the build that serves was deleted");
    }

    /// E6 with no build: five requests while the first reload is held run exactly two reloads, one after the other.
    /// Mutation: each request while a reload runs starts its own reload → 5 calls.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn five_requests_while_a_reload_is_held_run_exactly_two_reloads() {
        let calls = Arc::new(AtomicUsize::new(0));
        let (entered, enters) = std::sync::mpsc::channel();
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let source = Gated { calls: calls.clone(), entered, gate: gate.clone() };
        let reloader = Arc::new(Reloader::new(Box::new(source), Arc::new(NoTarget), "v".to_string()));
        reloader.request();
        let first = ferrobase_log::spawn_blocking(move || {
            let first = enters.recv_timeout(ferrobase_sync::test_support::HANG_GUARD);
            (first, enters)
        })
        .await
        .unwrap();
        let (first, enters) = first;
        assert_eq!(first, Ok(1));
        for _ in 0..4 {
            reloader.request();
        }
        gate.add_permits(1);
        if tokio::time::timeout(ferrobase_sync::test_support::HANG_GUARD, reloader.idle()).await.is_err() {
            panic!("the reloads did not end");
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(enters.try_iter().collect::<Vec<_>>(), [2]);
    }
}
