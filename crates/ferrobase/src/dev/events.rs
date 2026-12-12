//! The events of spec 5: one JSON line on stdout for each, and the seam of a test (spec 6).
use ferrobase_build::{Diagnostic, ReactCompilerReport};

use super::rules::Action;
use crate::build_command::json_line;

/// The most errors that a `failed` event holds; `omittedErrors` counts the others.
pub const MAX_ERRORS: usize = 20;

/// One event of the dev session (spec 5).
///
/// `build` is the number of the last good build whose output a page can see: it starts at 1 (0 when the first build
/// failed), and a good batch adds 1 when its action is not `none`. A failed batch and a batch with the action `none`
/// keep the number, so a page that got no frame still has the current number at its next `hello`.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(tag = "event", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Event {
    /// The server listens. Once.
    Ready {
        /// The URL of the app.
        url: String,
        /// The `seq` of the database.
        seq: u64,
        /// Always `dev`.
        mode: &'static str,
        /// The id of this run of the command.
        session: String,
        /// The build number.
        build: u64,
        /// The result of the first build.
        state: BuildState,
    },
    /// A change batch gave a good build.
    Built {
        /// The build number after the batch.
        build: u64,
        /// The changed paths, relative to the app.
        changed: Vec<String>,
        /// The strongest action that a page got (spec 10).
        action: Action,
        /// The time of the work for the batch, in milliseconds.
        duration_ms: u64,
        /// The warnings of the build.
        warnings: Vec<Diagnostic>,
        /// The React Compiler counts for the modules of this build.
        react_compiler: CompilerCounts,
    },
    /// A change batch gave a build error.
    Failed {
        /// The changed paths, relative to the app.
        changed: Vec<String>,
        /// The first [`MAX_ERRORS`] errors.
        errors: Vec<Diagnostic>,
        /// The number of errors after the first [`MAX_ERRORS`].
        omitted_errors: usize,
    },
    /// The server procedure of spec 15 ended.
    Backend {
        /// The result of the procedure.
        state: BackendState,
        /// The schema version of the running backend.
        schema_version: String,
        /// What failed or is pending.
        #[serde(skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// A page reported what it did with an update.
    Applied {
        /// The id of the page's client.
        client: String,
        /// The build number of the page.
        build: u64,
        /// What the page did.
        result: Action,
    },
}

/// The result of the first build, in the `ready` event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BuildState {
    /// The first build is good.
    Ok,
    /// The first build failed: the pages show the overlay.
    Failed,
}

/// The result of the server procedure (spec 15).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BackendState {
    /// A new backend runs.
    Restarted,
    /// The schemas, the server bundle and the migration files are the same: the backend did not start again.
    Unchanged,
    /// The schemas have a change with no migration file: the running backend stays.
    Pending,
    /// No new backend could start.
    Failed,
}

/// The React Compiler counts of a `built` event: the counts of [`ReactCompilerReport`], with no list of functions
/// (each event would print each skipped function again for each save).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompilerCounts {
    /// `on`, or the reason that the compiler is off.
    pub state: String,
    /// The files that the compiler changed.
    pub compiled_files: u64,
    /// The files that the compiler read and did not change.
    pub unchanged_files: u64,
    /// The files on which the compiler failed as a whole.
    pub failed_files: u64,
    /// The functions that the compiler did not compile.
    pub skipped_functions: u64,
    /// The files whose result came from the cache.
    pub cache_hits: u64,
    /// The files that the cache did not have.
    pub cache_misses: u64,
}

impl From<&ReactCompilerReport> for CompilerCounts {
    fn from(report: &ReactCompilerReport) -> Self {
        Self {
            state: report.state.clone(),
            compiled_files: report.compiled_files,
            unchanged_files: report.unchanged_files,
            failed_files: report.failed_files,
            skipped_functions: report.skipped_functions,
            cache_hits: report.cache_hits,
            cache_misses: report.cache_misses,
        }
    }
}

impl Event {
    /// The `failed` event: the first [`MAX_ERRORS`] errors, and the count of the others.
    #[must_use]
    pub fn failed(changed: Vec<String>, mut errors: Vec<Diagnostic>) -> Event {
        let omitted_errors = errors.len().saturating_sub(MAX_ERRORS);
        errors.truncate(MAX_ERRORS);
        Event::Failed { changed, errors, omitted_errors }
    }

    /// The event as one line of JSON ([`json_line`]), with the line end. A line end in a text is escaped, so the line
    /// has no other.
    #[must_use]
    pub fn line(&self) -> String {
        // `to_value` fails only for a map whose key is not a string, or for a `Serialize` that returns an error. These
        // types have neither, so the default (`null`) is never used.
        json_line(&serde_json::to_value(self).unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use ferrobase_build::{Diagnostic, ReactCompilerReport};

    use super::*;
    use crate::dev::rules::Action;

    fn report() -> ReactCompilerReport {
        ReactCompilerReport {
            state: "on".into(),
            compiler: Some("oxc_react_compiler 0.158.0".into()),
            compiled_files: 1,
            unchanged_files: 2,
            already_compiled_files: 9,
            failed_files: 3,
            flow_files: 9,
            skipped_functions: 4,
            opted_out_functions: 9,
            cache_hits: 5,
            cache_misses: 6,
            ..Default::default()
        }
    }

    #[test]
    fn each_event_is_one_json_line_with_the_fields_of_the_spec() {
        let ready = Event::Ready {
            url: "http://127.0.0.1:8080/".into(),
            seq: 3,
            mode: "dev",
            session: "s1".into(),
            build: 1,
            state: BuildState::Ok,
        };
        assert_eq!(
            ready.line(),
            "{\"event\":\"ready\",\"url\":\"http://127.0.0.1:8080/\",\"seq\":3,\"mode\":\"dev\",\"session\":\"s1\",\
             \"build\":1,\"state\":\"ok\"}\n"
        );
        let ready_failed = Event::Ready { url: "u".into(), seq: 0, mode: "dev", session: "s".into(), build: 0, state: BuildState::Failed };
        assert!(ready_failed.line().contains("\"build\":0,\"state\":\"failed\""), "{}", ready_failed.line());

        let built = Event::Built {
            build: 2,
            changed: vec!["app/index.tsx".into()],
            action: Action::Refresh,
            duration_ms: 12,
            warnings: vec![Diagnostic::new("unresolved_import", "x").in_file("app/index.tsx")],
            react_compiler: CompilerCounts::from(&report()),
        };
        assert_eq!(
            built.line(),
            "{\"event\":\"built\",\"build\":2,\"changed\":[\"app/index.tsx\"],\"action\":\"refresh\",\"durationMs\":12,\
             \"warnings\":[{\"code\":\"unresolved_import\",\"message\":\"x\",\"file\":\"app/index.tsx\"}],\
             \"reactCompiler\":{\"state\":\"on\",\"compiledFiles\":1,\"unchangedFiles\":2,\"failedFiles\":3,\
             \"skippedFunctions\":4,\"cacheHits\":5,\"cacheMisses\":6}}\n"
        );
        let value: serde_json::Value = serde_json::from_str(&built.line()).expect("JSON");
        let keys: Vec<&str> = value.as_object().expect("an object").keys().map(String::as_str).collect();
        assert_eq!(keys, ["event", "build", "changed", "action", "durationMs", "warnings", "reactCompiler"]);
        assert_eq!(value["reactCompiler"]["compiledFiles"], 1);

        let failed = Event::failed(vec!["lib/a.ts".into()], vec![Diagnostic::new("parse_error", "bad")]);
        assert_eq!(
            failed.line(),
            "{\"event\":\"failed\",\"changed\":[\"lib/a.ts\"],\"errors\":[{\"code\":\"parse_error\",\"message\":\"bad\"}],\
             \"omittedErrors\":0}\n"
        );

        let backend = Event::Backend { state: BackendState::Unchanged, schema_version: "v1".into(), message: None };
        assert_eq!(backend.line(), "{\"event\":\"backend\",\"state\":\"unchanged\",\"schemaVersion\":\"v1\"}\n");
        let backend_failed = Event::Backend { state: BackendState::Failed, schema_version: "v1".into(), message: Some("m".into()) };
        assert_eq!(backend_failed.line(), "{\"event\":\"backend\",\"state\":\"failed\",\"schemaVersion\":\"v1\",\"message\":\"m\"}\n");
        for (state, text) in [(BackendState::Restarted, "restarted"), (BackendState::Pending, "pending")] {
            let line = Event::Backend { state, schema_version: "v2".into(), message: None }.line();
            assert!(line.contains(&format!("\"state\":\"{text}\"")), "{line}");
        }

        let applied = Event::Applied { client: "c".into(), build: 2, result: Action::Refresh };
        assert_eq!(applied.line(), "{\"event\":\"applied\",\"client\":\"c\",\"build\":2,\"result\":\"refresh\"}\n");
        for (result, text) in [(Action::None, "none"), (Action::Css, "css"), (Action::Reload, "reload")] {
            let line = Event::Applied { client: "c".into(), build: 2, result }.line();
            assert!(line.contains(&format!("\"result\":\"{text}\"")), "{line}");
        }
    }

    #[test]
    fn failed_keeps_twenty_errors_and_counts_the_rest() {
        let errors: Vec<Diagnostic> = (0..23).map(|n| Diagnostic::new("parse_error", format!("error {n}"))).collect();
        let event = Event::failed(vec!["lib/a.ts".into()], errors.clone());
        let Event::Failed { errors: kept, omitted_errors, .. } = &event else {
            panic!("not a failed event: {event:?}");
        };
        assert_eq!(MAX_ERRORS, 20);
        assert_eq!(kept.as_slice(), &errors[..20]);
        assert_eq!(*omitted_errors, 3);
        let value: serde_json::Value = serde_json::from_str(&event.line()).expect("JSON");
        assert_eq!(value["errors"].as_array().expect("a list").len(), 20);
        assert_eq!(value["omittedErrors"], 3);

        let Event::Failed { errors: kept, omitted_errors, .. } = Event::failed(vec![], errors[..20].to_vec()) else {
            panic!("not a failed event");
        };
        assert_eq!((kept.len(), omitted_errors), (20, 0));
    }

    #[test]
    fn no_event_text_has_a_line_end_inside() {
        let event = Event::failed(
            vec!["lib/a\nb.ts".into()],
            vec![Diagnostic::new("parse_error", "first line\nsecond line\r\nthird").in_file("lib/a\nb.ts")],
        );
        let line = event.line();
        assert!(line.ends_with('\n'), "{line:?}");
        assert_eq!(line.matches('\n').count(), 1, "{line:?}");
        assert!(!line.contains('\r'), "{line:?}");
        let value: serde_json::Value = serde_json::from_str(&line).expect("JSON");
        assert_eq!(value["errors"][0]["message"], "first line\nsecond line\r\nthird");
    }
}
