//! The frames of the dev socket (spec 13): JSON text frames with the key `t`, and the errors as a page shows them
//! (spec 14).
use std::path::{Component, Path};

use ferrobase_build::Diagnostic;

use super::events::MAX_ERRORS;
use super::rules::Action;

/// The longest frame that a page can send, in bytes.
pub const MAX_CLIENT_FRAME: usize = 64 * 1024;
/// The most dev sockets at one time.
pub const MAX_DEV_SOCKETS: usize = 32;
/// The number of patches that the server keeps for `/__ferrobase/dev/payload/<file>`.
pub const KEPT_PATCHES: usize = 64;

/// A frame from a page.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(tag = "t", rename_all = "lowercase", deny_unknown_fields)]
pub enum ClientFrame {
    /// The first frame of a socket.
    Hello {
        /// The id that the shell made for the page.
        client: String,
        /// The session of the page's build.
        session: String,
        /// The build number of the page.
        build: u64,
    },
    /// A patch or a lazy chunk ran.
    Delivered {
        /// The name of the file.
        file: String,
    },
    /// What the page did with an update.
    Applied {
        /// The build number of the page after the update.
        build: u64,
        /// What the page did.
        result: Action,
    },
}

/// A frame to a page.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(tag = "t", rename_all = "lowercase")]
pub enum ServerFrame {
    /// The answer to `hello` of the current build.
    Ready {
        /// The current build number.
        build: u64,
        /// The current error, when there is one.
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<ErrorBody>,
    },
    /// New JavaScript, a new stylesheet, or both.
    Update {
        /// The build number after the update.
        build: u64,
        /// The JavaScript patch.
        #[serde(skip_serializing_if = "Option::is_none")]
        js: Option<JsUpdate>,
        /// The new stylesheet.
        #[serde(skip_serializing_if = "Option::is_none")]
        css: Option<CssUpdate>,
    },
    /// The page must load again.
    Reload {
        /// The current build number.
        build: u64,
        /// Why.
        reason: String,
    },
    /// An error for the overlay.
    Error(ErrorBody),
    /// The error of this kind is gone.
    Clear {
        /// The kind of the error that is gone.
        kind: ErrorKind,
    },
}

/// The errors of one kind, for the overlay.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ErrorBody {
    /// The kind of the errors.
    pub kind: ErrorKind,
    /// The errors (at most [`MAX_ERRORS`]).
    pub errors: Vec<PageError>,
}

/// The kind of an error frame (spec 14): `build` and `backend` cover the page, `schema` and `update` are a bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ErrorKind {
    /// The web task or the styles step failed.
    Build,
    /// No backend could start.
    Backend,
    /// A schema change has no migration file.
    Schema,
    /// The page could not apply an update.
    Update,
}

/// An error as a page shows it: the diagnostic, and up to five lines of the source around its line.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct PageError {
    /// The error.
    #[serde(flatten)]
    pub diagnostic: Diagnostic,
    /// The lines of the source around the error's line.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub source: Vec<SourceLine>,
}

/// One line of a source file.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SourceLine {
    /// The number of the line, from 1.
    pub line: usize,
    /// The text of the line, with no line end.
    pub text: String,
}

/// The JavaScript part of an update.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JsUpdate {
    /// The path of the patch (`/__ferrobase/dev/payload/<file>`).
    pub url: String,
    /// The number of the patch.
    pub seq: u32,
    /// The modules that the patch changes, relative to the app.
    pub changed_ids: Vec<String>,
}

/// The stylesheet part of an update.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CssUpdate {
    /// The path of the new stylesheet.
    pub href: String,
}

/// Why a frame of a page was refused. The socket closes.
#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    /// The frame is longer than [`MAX_CLIENT_FRAME`].
    #[error("the frame has {0} bytes; the limit is {MAX_CLIENT_FRAME}")]
    TooLong(usize),
    /// The frame is no JSON, has an unknown `t`, an unknown field, or a value of the wrong type.
    #[error("the frame is not valid: {0}")]
    Invalid(#[from] serde_json::Error),
}

/// A frame of a page: `Err` for text that is too long, is no JSON, has an unknown `t`, or has an unknown field.
///
/// # Errors
///
/// [`FrameError`].
pub fn parse_client_frame(text: &str) -> Result<ClientFrame, FrameError> {
    if text.len() > MAX_CLIENT_FRAME {
        return Err(FrameError::TooLong(text.len()));
    }
    Ok(serde_json::from_str(text)?)
}

/// The errors for a page (at most `MAX_ERRORS`). The source lines are read only for a file that is inside `app`
/// (no `..` component, no absolute path, not hidden); a file that cannot be read gives no lines.
#[must_use]
pub fn page_errors(app: &Path, errors: &[Diagnostic]) -> Vec<PageError> {
    errors
        .iter()
        .take(MAX_ERRORS)
        .map(|diagnostic| PageError { diagnostic: diagnostic.clone(), source: source_lines(app, diagnostic) })
        .collect()
}

/// The two lines before the diagnostic's line, its line and the two lines after it, of a file of the app that is not
/// hidden. The file is judged by its path as written and by its real path, so a link cannot lead out of the app or
/// into a hidden file.
fn source_lines(app: &Path, diagnostic: &Diagnostic) -> Vec<SourceLine> {
    // Lines count from 1: a line 0 names no line.
    let (Some(file), Some(line)) = (diagnostic.file.as_deref(), diagnostic.line.filter(|line| *line > 0)) else { return Vec::new() };
    let Some(text) = app_file_text(app, Path::new(file)) else { return Vec::new() };
    let first = line.saturating_sub(2).max(1);
    text.lines()
        .enumerate()
        .map(|(index, text)| (index + 1, text))
        .filter(|(number, _)| (first..=line + 2).contains(number))
        .map(|(number, text)| SourceLine { line: number, text: text.to_string() })
        .collect()
}

/// The text of `file` (relative to `app`) when it is a file of the app that is not hidden, by its path and by its
/// real path.
fn app_file_text(app: &Path, file: &Path) -> Option<String> {
    if !plain_relative(file) {
        return None;
    }
    let app = app.canonicalize().ok()?;
    let real = app.join(file).canonicalize().ok()?;
    if !plain_relative(real.strip_prefix(&app).ok()?) {
        return None;
    }
    std::fs::read_to_string(real).ok()
}

/// Whether `path` is relative, has only plain parts, and no part is hidden (starts with `.`).
fn plain_relative(path: &Path) -> bool {
    path.components().all(|part| matches!(part, Component::Normal(name) if !name.to_string_lossy().starts_with('.')))
        && path.components().next().is_some()
}

#[cfg(test)]
mod tests {
    use ferrobase_build::Diagnostic;

    use super::*;
    use crate::dev::rules::Action;

    fn json(frame: &ServerFrame) -> String {
        serde_json::to_string(frame).unwrap()
    }

    #[test]
    fn each_frame_to_json_and_back() {
        let error = ErrorBody {
            kind: ErrorKind::Build,
            errors: vec![PageError {
                diagnostic: Diagnostic::new("parse_error", "bad").in_file("app/a.tsx").at(2, 3),
                source: vec![SourceLine { line: 1, text: "one".into() }, SourceLine { line: 2, text: "two".into() }],
            }],
        };
        let errors = "[{\"code\":\"parse_error\",\"message\":\"bad\",\"file\":\"app/a.tsx\",\"line\":2,\"column\":3,\
                      \"source\":[{\"line\":1,\"text\":\"one\"},{\"line\":2,\"text\":\"two\"}]}]";
        let rows = [
            (ServerFrame::Ready { build: 1, error: None }, "{\"t\":\"ready\",\"build\":1}".to_string()),
            (
                ServerFrame::Ready { build: 0, error: Some(error.clone()) },
                format!("{{\"t\":\"ready\",\"build\":0,\"error\":{{\"kind\":\"build\",\"errors\":{errors}}}}}"),
            ),
            (
                ServerFrame::Update {
                    build: 3,
                    js: Some(JsUpdate {
                        url: "/__ferrobase/dev/payload/hmr_patch_1.js".into(),
                        seq: 1,
                        changed_ids: vec!["app/index.tsx".into()],
                    }),
                    css: None,
                },
                "{\"t\":\"update\",\"build\":3,\"js\":{\"url\":\"/__ferrobase/dev/payload/hmr_patch_1.js\",\"seq\":1,\
                 \"changedIds\":[\"app/index.tsx\"]}}"
                    .to_string(),
            ),
            (
                ServerFrame::Update { build: 4, js: None, css: Some(CssUpdate { href: "/assets/app-1.css".into() }) },
                "{\"t\":\"update\",\"build\":4,\"css\":{\"href\":\"/assets/app-1.css\"}}".to_string(),
            ),
            (ServerFrame::Reload { build: 5, reason: "engine".into() }, "{\"t\":\"reload\",\"build\":5,\"reason\":\"engine\"}".to_string()),
            (ServerFrame::Error(error.clone()), format!("{{\"t\":\"error\",\"kind\":\"build\",\"errors\":{errors}}}")),
            (ServerFrame::Clear { kind: ErrorKind::Backend }, "{\"t\":\"clear\",\"kind\":\"backend\"}".to_string()),
        ];
        for (frame, expected) in rows {
            assert_eq!(json(&frame), expected);
        }
        for (kind, text) in
            [(ErrorKind::Build, "build"), (ErrorKind::Backend, "backend"), (ErrorKind::Schema, "schema"), (ErrorKind::Update, "update")]
        {
            assert_eq!(json(&ServerFrame::Clear { kind }), format!("{{\"t\":\"clear\",\"kind\":\"{text}\"}}"));
        }

        assert_eq!(
            parse_client_frame("{\"t\":\"hello\",\"client\":\"c\",\"session\":\"s\",\"build\":2}").unwrap(),
            ClientFrame::Hello { client: "c".into(), session: "s".into(), build: 2 }
        );
        assert_eq!(
            parse_client_frame("{\"t\":\"delivered\",\"file\":\"hmr_patch_1.js\"}").unwrap(),
            ClientFrame::Delivered { file: "hmr_patch_1.js".into() }
        );
        for (text, result) in [("refresh", Action::Refresh), ("css", Action::Css), ("none", Action::None), ("reload", Action::Reload)] {
            assert_eq!(
                parse_client_frame(&format!("{{\"t\":\"applied\",\"build\":3,\"result\":\"{text}\"}}")).unwrap(),
                ClientFrame::Applied { build: 3, result }
            );
        }
    }

    #[test]
    fn an_unknown_t_an_unknown_field_and_a_long_frame_are_refused() {
        let long = format!("{{\"t\":\"delivered\",\"file\":\"{}\"}}", "a".repeat(MAX_CLIENT_FRAME));
        let refused = [
            "{\"t\":\"run\",\"cmd\":\"x\"}",
            "{\"t\":\"delivered\",\"file\":\"a\",\"x\":1}",
            "not json",
            "{\"t\":\"hello\",\"client\":\"c\",\"session\":\"s\",\"build\":-1}",
            "{\"t\":\"applied\",\"build\":1,\"result\":\"explode\"}",
            "{\"file\":\"a\"}",
            long.as_str(),
        ];
        for text in refused {
            assert!(parse_client_frame(text).is_err(), "{}", &text[..text.len().min(80)]);
        }
        // The limit: 64 KiB is a frame, 64 KiB and 1 byte is not.
        let prefix = "{\"t\":\"delivered\",\"file\":\"";
        let fits = format!("{prefix}{}\"}}", "a".repeat(MAX_CLIENT_FRAME - prefix.len() - 2));
        assert_eq!(fits.len(), MAX_CLIENT_FRAME);
        assert!(parse_client_frame(&fits).is_ok());
        let over = format!("{prefix}{}\"}}", "a".repeat(MAX_CLIENT_FRAME - prefix.len() - 1));
        assert_eq!(over.len(), MAX_CLIENT_FRAME + 1);
        assert!(matches!(parse_client_frame(&over), Err(FrameError::TooLong(_))));
        assert_eq!((MAX_CLIENT_FRAME, MAX_DEV_SOCKETS, KEPT_PATCHES), (64 * 1024, 32, 64));
    }

    #[test]
    fn page_errors_have_two_lines_before_and_after_and_read_nothing_outside_the_app() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let app = base.join("app");
        std::fs::create_dir_all(app.join("lib")).unwrap();
        let text: String = (1..=10).map(|n| format!("line {n}\r\n")).collect();
        std::fs::write(app.join("lib/a.ts"), text).unwrap();
        std::fs::write(base.join("secret.txt"), "secret 1\nsecret 2\n").unwrap();
        std::fs::write(app.join(".env"), "TOKEN=secret\n").unwrap();
        std::os::unix::fs::symlink(base.join("secret.txt"), app.join("lib/out.ts")).unwrap();
        let lines = |errors: &[PageError]| -> Vec<Vec<(usize, String)>> {
            errors.iter().map(|error| error.source.iter().map(|line| (line.line, line.text.clone())).collect()).collect()
        };
        let at = |file: &str, line: usize| Diagnostic::new("parse_error", "bad").in_file(file).at(line, 1);

        let got = page_errors(&app, &[at("lib/a.ts", 5), at("lib/a.ts", 1), at("lib/a.ts", 10)]);
        let expected = |range: std::ops::RangeInclusive<usize>| range.map(|n| (n, format!("line {n}"))).collect::<Vec<_>>();
        assert_eq!(lines(&got), [expected(3..=7), expected(1..=3), expected(8..=10)]);
        assert_eq!(got[0].diagnostic, at("lib/a.ts", 5));

        let outside = [
            at("../secret.txt", 1),
            at(&base.join("secret.txt").display().to_string(), 1),
            at("/etc/passwd", 1),
            at(".env", 1),
            at("lib/out.ts", 1),
            at("lib/missing.ts", 1),
            Diagnostic::new("parse_error", "bad").in_file("lib/a.ts"),
            Diagnostic::new("parse_error", "no file"),
        ];
        let got = page_errors(&app, &outside);
        assert_eq!(got.len(), outside.len());
        assert!(got.iter().all(|error| error.source.is_empty()), "{got:#?}");
        let text = serde_json::to_string(&got).unwrap();
        assert!(!text.contains("secret 1") && !text.contains("TOKEN") && !text.contains("root:"), "{text}");

        let many: Vec<Diagnostic> = (0..23).map(|n| at("lib/a.ts", n % 10 + 1)).collect();
        assert_eq!(page_errors(&app, &many).len(), 20);
    }

    /// The frames of the review of Task 19: duplicate keys, wrong number types, a wrong case, a byte order mark,
    /// trailing text, deep nesting and a long text are refused; the order of the keys and the text of `file` are free.
    #[test]
    fn the_frames_of_the_review_are_parsed_or_refused() {
        let deep = format!("{{\"t\":\"applied\",\"build\":1,\"result\":{}1{}}}", "[".repeat(5000), "]".repeat(5000));
        let long = format!("{{\"t\":\"delivered\",\"file\":\"{}\"}}", "é".repeat(40_000));
        let refused = [
            r#"{"t":"hello","t":"run","client":"c","session":"s","build":1}"#,
            r#"{"t":"hello","client":"c","client":"d","session":"s","build":1}"#,
            r#"{"t":"hello","client":"c","session":"s","build":1.0}"#,
            r#"{"t":"hello","client":"c","session":"s","build":18446744073709551616}"#,
            r#"{"t":"HELLO","client":"c","session":"s","build":1}"#,
            r#"{"t":"applied","build":1,"result":"REFRESH"}"#,
            r#"{"t":"delivered","file":"a"} trailing"#,
            r#"[{"t":"delivered","file":"a"}]"#,
            r#"{"t":null}"#,
            r#"{"t":"ready","build":1}"#,
            "\u{feff}{\"t\":\"delivered\",\"file\":\"a\"}",
            deep.as_str(),
            long.as_str(),
        ];
        for text in refused {
            assert!(parse_client_frame(text).is_err(), "{}", text.chars().take(80).collect::<String>());
        }
        assert_eq!(
            parse_client_frame(r#"{"build":1,"t":"applied","result":"css"}"#).unwrap(),
            ClientFrame::Applied { build: 1, result: Action::Css }
        );
        // The file of `delivered` is a name that the server looks up among its own files; any text is only a name.
        assert_eq!(
            parse_client_frame(r#"{"t":"delivered","file":"../../etc/passwd"}"#).unwrap(),
            ClientFrame::Delivered { file: "../../etc/passwd".into() }
        );
    }

    /// The source lines of the review of Task 19: a line 0 or a line past the end gives none; a link to a directory
    /// outside the app gives none; a path with `.` or `//` gives the file's lines; a file under `node_modules` gives
    /// its lines (it is not hidden); a directory gives none.
    #[test]
    fn the_source_lines_of_the_review_are_given_or_not() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let app = base.join(".hidden-parent/app");
        std::fs::create_dir_all(app.join("app")).unwrap();
        std::fs::write(app.join("app/a.tsx"), "1\n2\n3\n4\n5\n6\n").unwrap();
        std::fs::create_dir_all(base.join("out")).unwrap();
        std::fs::write(base.join("out/s.ts"), "SECRET1\nSECRET2\n").unwrap();
        std::os::unix::fs::symlink(base.join("out"), app.join("lib")).unwrap();
        std::fs::create_dir_all(app.join("node_modules/pkg")).unwrap();
        std::fs::write(app.join("node_modules/pkg/i.js"), "nm1\nnm2\n").unwrap();
        let at = |file: &str, line: usize| Diagnostic::new("x", "m").in_file(file).at(line, 1);
        let rows: [(Diagnostic, &[usize]); 9] = [
            (at("app/a.tsx", 1), &[1, 2, 3]),
            (at("app/a.tsx", 0), &[]),
            (at("app/a.tsx", 6), &[4, 5, 6]),
            (at("app/a.tsx", 99), &[]),
            (at("lib/s.ts", 1), &[]),
            (at("node_modules/pkg/i.js", 1), &[1, 2]),
            (at("app/./a.tsx", 1), &[1, 2, 3]),
            (at("app//a.tsx", 1), &[1, 2, 3]),
            (at("app", 1), &[]),
        ];
        let diagnostics: Vec<Diagnostic> = rows.iter().map(|(diagnostic, _)| diagnostic.clone()).collect();
        for ((diagnostic, expected), error) in rows.iter().zip(page_errors(&app, &diagnostics)) {
            let lines: Vec<usize> = error.source.iter().map(|line| line.line).collect();
            assert_eq!(lines, *expected, "{:?}:{:?}", diagnostic.file, diagnostic.line);
        }
    }
}
