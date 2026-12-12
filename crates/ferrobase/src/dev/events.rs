//! The events of spec 5: one JSON line on stdout for each, and the seam of a test (spec 6).
use ferrobase_build::{Diagnostic, ReactCompilerReport};

use super::frames::{ClientPlatform, LogLevel};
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
        /// The native engines, each with its build number and the result of its first build (spec 6 of 5e).
        native: Vec<NativeReady>,
        /// The address of the server for each kind of device (spec 12 of 5e).
        addresses: Vec<Address>,
        /// The URL of the LAN listener.
        #[serde(skip_serializing_if = "Option::is_none")]
        lan_url: Option<String>,
        /// The URL of the TLS listener.
        #[serde(skip_serializing_if = "Option::is_none")]
        tls_url: Option<String>,
        /// The URL of the dev CA certificate.
        #[serde(skip_serializing_if = "Option::is_none")]
        ca_url: Option<String>,
        /// The SHA-256 fingerprint of the dev CA certificate, which a user compares on a phone before trusting it.
        #[serde(skip_serializing_if = "Option::is_none")]
        ca_fingerprint: Option<String>,
    },
    /// A change batch gave a good build of one engine.
    Built {
        /// The platform of the engine.
        platform: ClientPlatform,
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
    /// A change batch gave a build error of one engine.
    Failed {
        /// The platform of the engine.
        platform: ClientPlatform,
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
        /// The platform of the client.
        platform: ClientPlatform,
        /// The build number of the page.
        build: u64,
        /// What the page did.
        result: Action,
    },
    /// A bundle answer to a phone ended (spec 6 of 5e).
    Bundle {
        /// The platform of the bundle.
        platform: ClientPlatform,
        /// The build number of the bundle.
        build: u64,
        /// The bytes of the body.
        bytes: u64,
        /// The time from the request to the end of the body, in milliseconds.
        duration_ms: u64,
        /// The answer was `multipart/mixed`.
        multipart: bool,
    },
    /// A native client connected to the dev socket or left it.
    Native {
        /// The id of the client.
        client: String,
        /// The platform of the client.
        platform: ClientPlatform,
        /// Connected or gone.
        state: NativeState,
        /// The runtime version of the binary, when it gave one.
        #[serde(skip_serializing_if = "Option::is_none")]
        fingerprint: Option<String>,
        /// A warning about the client.
        #[serde(skip_serializing_if = "Option::is_none")]
        warning: Option<String>,
    },
    /// A phone sent a `log` frame.
    Log {
        /// The id of the client.
        client: String,
        /// The platform of the client.
        platform: ClientPlatform,
        /// The `console` function.
        level: LogLevel,
        /// The text.
        message: String,
    },
}

/// A native engine in the `ready` event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct NativeReady {
    /// The platform of the engine.
    pub platform: ClientPlatform,
    /// The build number of the engine.
    pub build: u64,
    /// The result of its first build.
    pub state: BuildState,
}

/// One address of the server in the `ready` event (spec 12 of 5e).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Address {
    /// The kind of device that uses the address.
    pub target: &'static str,
    /// The URL.
    pub url: String,
}

/// The state of a native client in the `native` event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum NativeState {
    /// The client sent a good `hello`.
    Connected,
    /// The socket of the client closed.
    Gone,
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
    /// The `failed` event of the engine of `platform`: the first [`MAX_ERRORS`] errors, and the count of the others.
    #[must_use]
    pub fn failed(platform: ClientPlatform, changed: Vec<String>, mut errors: Vec<Diagnostic>) -> Event {
        let omitted_errors = errors.len().saturating_sub(MAX_ERRORS);
        errors.truncate(MAX_ERRORS);
        Event::Failed { platform, changed, errors, omitted_errors }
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
    use crate::dev::frames::{ClientPlatform, LogLevel};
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
            native: Vec::new(),
            addresses: Vec::new(),
            lan_url: None,
            tls_url: None,
            ca_url: None,
            ca_fingerprint: None,
        };
        assert_eq!(
            ready.line(),
            "{\"event\":\"ready\",\"url\":\"http://127.0.0.1:8080/\",\"seq\":3,\"mode\":\"dev\",\"session\":\"s1\",\
             \"build\":1,\"state\":\"ok\",\"native\":[],\"addresses\":[]}\n"
        );
        let ready_failed = Event::Ready {
            url: "u".into(),
            seq: 0,
            mode: "dev",
            session: "s".into(),
            build: 0,
            state: BuildState::Failed,
            native: Vec::new(),
            addresses: Vec::new(),
            lan_url: None,
            tls_url: None,
            ca_url: None,
            ca_fingerprint: None,
        };
        assert!(ready_failed.line().contains("\"build\":0,\"state\":\"failed\""), "{}", ready_failed.line());

        let built = Event::Built {
            platform: ClientPlatform::Web,
            build: 2,
            changed: vec!["app/index.tsx".into()],
            action: Action::Refresh,
            duration_ms: 12,
            warnings: vec![Diagnostic::new("unresolved_import", "x").in_file("app/index.tsx")],
            react_compiler: CompilerCounts::from(&report()),
        };
        assert_eq!(
            built.line(),
            "{\"event\":\"built\",\"platform\":\"web\",\"build\":2,\"changed\":[\"app/index.tsx\"],\"action\":\"refresh\",\
             \"durationMs\":12,\"warnings\":[{\"code\":\"unresolved_import\",\"message\":\"x\",\"file\":\"app/index.tsx\"}],\
             \"reactCompiler\":{\"state\":\"on\",\"compiledFiles\":1,\"unchangedFiles\":2,\"failedFiles\":3,\
             \"skippedFunctions\":4,\"cacheHits\":5,\"cacheMisses\":6}}\n"
        );
        let value: serde_json::Value = serde_json::from_str(&built.line()).expect("JSON");
        let keys: Vec<&str> = value.as_object().expect("an object").keys().map(String::as_str).collect();
        assert_eq!(keys, ["event", "platform", "build", "changed", "action", "durationMs", "warnings", "reactCompiler"]);
        assert_eq!(value["reactCompiler"]["compiledFiles"], 1);

        let failed = Event::failed(ClientPlatform::Web, vec!["lib/a.ts".into()], vec![Diagnostic::new("parse_error", "bad")]);
        assert_eq!(
            failed.line(),
            "{\"event\":\"failed\",\"platform\":\"web\",\"changed\":[\"lib/a.ts\"],\
             \"errors\":[{\"code\":\"parse_error\",\"message\":\"bad\"}],\"omittedErrors\":0}\n"
        );

        let backend = Event::Backend { state: BackendState::Unchanged, schema_version: "v1".into(), message: None };
        assert_eq!(backend.line(), "{\"event\":\"backend\",\"state\":\"unchanged\",\"schemaVersion\":\"v1\"}\n");
        let backend_failed = Event::Backend { state: BackendState::Failed, schema_version: "v1".into(), message: Some("m".into()) };
        assert_eq!(backend_failed.line(), "{\"event\":\"backend\",\"state\":\"failed\",\"schemaVersion\":\"v1\",\"message\":\"m\"}\n");
        for (state, text) in [(BackendState::Restarted, "restarted"), (BackendState::Pending, "pending")] {
            let line = Event::Backend { state, schema_version: "v2".into(), message: None }.line();
            assert!(line.contains(&format!("\"state\":\"{text}\"")), "{line}");
        }

        let applied = Event::Applied { client: "c".into(), platform: ClientPlatform::Web, build: 2, result: Action::Refresh };
        assert_eq!(applied.line(), "{\"event\":\"applied\",\"client\":\"c\",\"platform\":\"web\",\"build\":2,\"result\":\"refresh\"}\n");
        for (result, text) in [(Action::None, "none"), (Action::Css, "css"), (Action::Reload, "reload")] {
            let line = Event::Applied { client: "c".into(), platform: ClientPlatform::Web, build: 2, result }.line();
            assert!(line.contains(&format!("\"result\":\"{text}\"")), "{line}");
        }
    }

    #[test]
    fn the_events_of_native_dev_are_json_lines_with_the_fields_of_the_spec() {
        let ready = Event::Ready {
            url: "http://127.0.0.1:8081/".into(),
            seq: 3,
            mode: "dev",
            session: "s1".into(),
            build: 1,
            state: BuildState::Ok,
            native: vec![
                NativeReady { platform: ClientPlatform::Android, build: 1, state: BuildState::Ok },
                NativeReady { platform: ClientPlatform::Ios, build: 0, state: BuildState::Failed },
            ],
            addresses: vec![Address { target: "ios-simulator", url: "http://127.0.0.1:8081".into() }],
            lan_url: None,
            tls_url: None,
            ca_url: None,
            ca_fingerprint: None,
        };
        assert_eq!(
            ready.line(),
            "{\"event\":\"ready\",\"url\":\"http://127.0.0.1:8081/\",\"seq\":3,\"mode\":\"dev\",\"session\":\"s1\",\"build\":1,\
             \"state\":\"ok\",\"native\":[{\"platform\":\"android\",\"build\":1,\"state\":\"ok\"},\
             {\"platform\":\"ios\",\"build\":0,\"state\":\"failed\"}],\
             \"addresses\":[{\"target\":\"ios-simulator\",\"url\":\"http://127.0.0.1:8081\"}]}\n"
        );
        let urls = Event::Ready {
            url: "u".into(),
            seq: 0,
            mode: "dev",
            session: "s".into(),
            build: 1,
            state: BuildState::Ok,
            native: Vec::new(),
            addresses: Vec::new(),
            lan_url: Some("http://192.168.1.2:8081".into()),
            tls_url: Some("https://127.0.0.1:8443".into()),
            ca_url: Some("http://127.0.0.1:8081/__ferrobase/dev/ca.pem".into()),
            ca_fingerprint: Some("AB:CD".into()),
        };
        assert!(
            urls.line().ends_with(
                "\"native\":[],\"addresses\":[],\"lanUrl\":\"http://192.168.1.2:8081\",\"tlsUrl\":\"https://127.0.0.1:8443\",\
                 \"caUrl\":\"http://127.0.0.1:8081/__ferrobase/dev/ca.pem\",\"caFingerprint\":\"AB:CD\"}\n"
            ),
            "{}",
            urls.line()
        );

        let built = Event::Built {
            platform: ClientPlatform::Ios,
            build: 2,
            changed: vec!["app/index.tsx".into()],
            action: Action::Reload,
            duration_ms: 12,
            warnings: Vec::new(),
            react_compiler: CompilerCounts::from(&ReactCompilerReport { state: "on".into(), ..Default::default() }),
        };
        assert_eq!(
            built.line(),
            "{\"event\":\"built\",\"platform\":\"ios\",\"build\":2,\"changed\":[\"app/index.tsx\"],\"action\":\"reload\",\
             \"durationMs\":12,\"warnings\":[],\"reactCompiler\":{\"state\":\"on\",\"compiledFiles\":0,\"unchangedFiles\":0,\
             \"failedFiles\":0,\"skippedFunctions\":0,\"cacheHits\":0,\"cacheMisses\":0}}\n"
        );
        let failed = Event::failed(ClientPlatform::Android, vec!["lib/a.ts".into()], vec![Diagnostic::new("parse_error", "bad")]);
        assert_eq!(
            failed.line(),
            "{\"event\":\"failed\",\"platform\":\"android\",\"changed\":[\"lib/a.ts\"],\
             \"errors\":[{\"code\":\"parse_error\",\"message\":\"bad\"}],\"omittedErrors\":0}\n"
        );
        let applied = Event::Applied { client: "c".into(), platform: ClientPlatform::Ios, build: 4, result: Action::Reload };
        assert_eq!(applied.line(), "{\"event\":\"applied\",\"client\":\"c\",\"platform\":\"ios\",\"build\":4,\"result\":\"reload\"}\n");

        let bundle = Event::Bundle { platform: ClientPlatform::Android, build: 3, bytes: 4_096, duration_ms: 70, multipart: true };
        assert_eq!(
            bundle.line(),
            "{\"event\":\"bundle\",\"platform\":\"android\",\"build\":3,\"bytes\":4096,\"durationMs\":70,\"multipart\":true}\n"
        );
        let native = Event::Native {
            client: "c".into(),
            platform: ClientPlatform::Ios,
            state: NativeState::Connected,
            fingerprint: Some("f1".into()),
            warning: Some("w".into()),
        };
        assert_eq!(
            native.line(),
            "{\"event\":\"native\",\"client\":\"c\",\"platform\":\"ios\",\"state\":\"connected\",\"fingerprint\":\"f1\",\
             \"warning\":\"w\"}\n"
        );
        let gone = Event::Native {
            client: "c".into(),
            platform: ClientPlatform::Android,
            state: NativeState::Gone,
            fingerprint: None,
            warning: None,
        };
        assert_eq!(gone.line(), "{\"event\":\"native\",\"client\":\"c\",\"platform\":\"android\",\"state\":\"gone\"}\n");
        let log = Event::Log { client: "c".into(), platform: ClientPlatform::Ios, level: LogLevel::Warn, message: "a\u{1b}[2J\nb".into() };
        assert_eq!(
            log.line(),
            "{\"event\":\"log\",\"client\":\"c\",\"platform\":\"ios\",\"level\":\"warn\",\"message\":\"a\\u001b[2J\\nb\"}\n"
        );
    }

    /// Review 13, item 4: the next line and the line and paragraph separators are line ends for some readers of the
    /// events (JavaScript before ES2019, some terminals); the line of a `log` event has them as escapes.
    #[test]
    fn a_log_event_escapes_the_unicode_line_ends() {
        let log = Event::Log {
            client: "c".into(),
            platform: ClientPlatform::Ios,
            level: LogLevel::Log,
            message: "a\u{85}b\u{2028}c\u{2029}d".into(),
        };
        let line = log.line();
        assert!(line.ends_with("\"message\":\"a\\u0085b\\u2028c\\u2029d\"}\n"), "{line:?}");
        let parsed: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(parsed["message"], "a\u{85}b\u{2028}c\u{2029}d");
    }

    #[test]
    fn failed_keeps_twenty_errors_and_counts_the_rest() {
        let errors: Vec<Diagnostic> = (0..23).map(|n| Diagnostic::new("parse_error", format!("error {n}"))).collect();
        let event = Event::failed(ClientPlatform::Web, vec!["lib/a.ts".into()], errors.clone());
        let Event::Failed { errors: kept, omitted_errors, .. } = &event else {
            panic!("not a failed event: {event:?}");
        };
        assert_eq!(MAX_ERRORS, 20);
        assert_eq!(kept.as_slice(), &errors[..20]);
        assert_eq!(*omitted_errors, 3);
        let value: serde_json::Value = serde_json::from_str(&event.line()).expect("JSON");
        assert_eq!(value["errors"].as_array().expect("a list").len(), 20);
        assert_eq!(value["omittedErrors"], 3);

        let Event::Failed { errors: kept, omitted_errors, .. } = Event::failed(ClientPlatform::Web, vec![], errors[..20].to_vec()) else {
            panic!("not a failed event");
        };
        assert_eq!((kept.len(), omitted_errors), (20, 0));
    }

    #[test]
    fn no_event_text_has_a_line_end_inside() {
        let event = Event::failed(
            ClientPlatform::Web,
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
