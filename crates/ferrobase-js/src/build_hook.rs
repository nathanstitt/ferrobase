//! The build hooks (`hooks.build`, G67): one call for each package whose done-mark is not the build of the pool. The
//! call is a top-level call on a `Class::Job` place with the limits of a job run; its callback runs in one
//! `db.transaction` with full authority, and `build.done` puts the mark in that transaction.

use std::sync::Arc;
use std::time::Instant;

use ferrobase_data::{Database, Origin, PackageName};
use tracing::Instrument as _;

use crate::trace::{Outcome, record_end};
use crate::{CallError, Class, Pool, TopCall, TopTarget};

impl Pool {
    /// Runs the build hook of each package of the current generation whose done-mark is not the build id of that
    /// generation, in the load order, one at a time, each one time. A failure never stops the caller: it is the `error`
    /// event `build_hook_failed`, it leaves no mark, and the next call runs that hook again. Call it after `attach`; with
    /// no database it does nothing.
    pub async fn run_build_hooks(self: &Arc<Self>) {
        let registrations = self.registrations();
        if registrations.builds.is_empty() {
            return;
        }
        let Some(database) = self.database() else { return };
        let bundle = self.current_bundle();
        for package in bundle.packages.iter().map(|loaded| &loaded.package) {
            if registrations.builds.contains_key(package) {
                self.run_build_hook(&database, package, &bundle.build_id).await;
            }
        }
    }

    async fn run_build_hook(self: &Arc<Self>, database: &Arc<Database>, package: &PackageName, build_id: &str) {
        let (reader, name) = (database.clone(), package.as_str().to_string());
        let previous = match ferrobase_log::spawn_blocking(move || reader.build_done(&name)).await {
            Ok(Ok(previous)) => previous,
            Ok(Err(error)) => return unread(package, &error),
            Err(error) => return unread(package, &error),
        };
        if previous.as_deref() == Some(build_id) {
            return;
        }
        let span = tracing::info_span!(
            "ferrobase.build_hook",
            package = package.as_str(),
            kind = "build",
            build_id,
            previous_build_id = previous.as_deref(),
            duration_us = tracing::field::Empty,
            outcome = tracing::field::Empty,
            reason = tracing::field::Empty,
        );
        let started = Instant::now();
        let input = serde_json::json!({ "buildId": build_id, "previousBuildId": previous, "package": package.as_str() });
        let call = TopCall {
            target: TopTarget::Build { package: package.clone(), build_id: build_id.to_string() },
            input: input.to_string(),
            origin: Origin::new("build".to_string(), None),
            limit: self.call_limit(),
            wall_limit: self.call_wall_limit(),
            job: None,
            route: None,
            seq: None,
            listener: None,
        };
        let result = async {
            // This wait has no limit of its own. It ends, because each call that holds a place has a limit.
            match self.place(Class::Job).await {
                Some(place) => place.run(call).await,
                None => Err(CallError::Recreated("thread_ended")),
            }
        }
        .instrument(span.clone())
        .await;
        record_end(&span, started, Outcome::of_result(&result));
        if let Err(failure) = result {
            span.in_scope(|| {
                tracing::error!(
                    event = "build_hook_failed",
                    package = package.as_str(),
                    error = %crate::jobs::error_text(&failure),
                    "build_hook_failed: the build hook did not end well; if it did not commit, its writes are rolled back and it runs again at the next start"
                );
            });
        }
    }
}

/// The mark of `package` could not be read: the hook does not run now.
fn unread(package: &PackageName, error: &dyn std::fmt::Display) {
    tracing::error!(
        event = "build_hook_failed",
        package = package.as_str(),
        error = %error,
        "build_hook_failed: the mark of the build hook could not be read; it runs at the next start"
    );
}
