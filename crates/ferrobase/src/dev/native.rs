//! The answers of the stock React Native dev paths (spec 7 of part 5e), as pure functions: the status text, the bundle
//! path and its `platform`, the JSON error of a bundle request, the plain answer, and the paths that always answer 404.
//! The session (Task 15) routes the requests to them.
use std::{path::Path, sync::Arc};

use axum::{
    body::{Body, Bytes},
    http::{HeaderValue, StatusCode, header},
    response::Response,
};
use ferrobase_build::{Diagnostic, Platform};
use serde::Serialize;

use super::guard;

/// The body of `GET /status` when the session has a native engine.
pub const STATUS_BODY: &str = "packager-status:running";

/// The most errors in the JSON error of a bundle request.
const MAX_BUNDLE_ERRORS: usize = 20;

/// The longest `platform` value that the JSON error repeats, in characters.
const MAX_ECHO: usize = 32;

/// The paths that always answer 404 (spec 7, the last row): the server starts no program, has no debugger, and serves
/// no update.
const REFUSED: [&str; 7] = ["/open-stack-frame", "/open-url", "/open-debugger", "/inspector", "/json", "/debugger-frontend", "/ota/v1"];

/// True for a path whose last segment ends with `.bundle`.
#[must_use]
pub fn is_bundle_path(path: &str) -> bool {
    path.rsplit('/').next().is_some_and(|last| last.ends_with(".bundle"))
}

/// The `platform` of a bundle or asset query. `None`: the query has no `platform`.
///
/// The value is compared as written (no percent-decoding): React Native writes `ios` or `android`. A query with two
/// `platform` values is an error, so no part of the server reads a value that another part did not.
#[must_use]
pub fn query_platform(query: Option<&str>) -> Option<Result<Platform, String>> {
    let values: Vec<&str> = query?
        .split('&')
        .filter_map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (key == "platform").then_some(value)
        })
        .collect();
    match values.as_slice() {
        [] => None,
        ["ios"] => Some(Ok(Platform::Ios)),
        ["android"] => Some(Ok(Platform::Android)),
        [other] => Some(Err((*other).to_string())),
        _ => Some(Err(format!("{} platform values", values.len()))),
    }
}

/// The JSON error of spec 7.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BundleErrorBody {
    /// The code of the first build error, `native_dev_disabled` or `bad_platform`.
    #[serde(rename = "type")]
    pub kind: String,
    /// The whole error in one text: the only field that the iOS red screen shows.
    pub message: String,
    /// The errors, at most 20.
    pub errors: Vec<BundleErrorItem>,
}

/// One error of [`BundleErrorBody`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BundleErrorItem {
    /// What is wrong.
    pub description: String,
    /// The file, relative to the app.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    /// The line, from 1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_number: Option<u32>,
    /// The column, from 1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,
}

impl BundleErrorBody {
    /// The error of a request whose `platform` is absent or is not `ios` or `android` (status 400).
    #[must_use]
    pub fn bad_platform(given: Option<&str>) -> BundleErrorBody {
        let message = match given {
            Some(given) => {
                let echo: String = given.chars().take(MAX_ECHO).collect();
                format!("The bundle request has the platform {echo:?}; the dev server makes a bundle for ios or android only")
            }
            None => "The bundle request has no platform; ask with platform=ios or platform=android".to_string(),
        };
        BundleErrorBody { kind: "bad_platform".into(), message, errors: Vec::new() }
    }

    /// The error of a request for a platform with no engine (status 404): the message names `--native <platform>`.
    #[must_use]
    pub fn no_engine(platform: Platform) -> BundleErrorBody {
        let message = format!("ferrobase dev has no {platform} engine: start it with --native {platform}");
        BundleErrorBody { kind: "native_dev_disabled".into(), message, errors: Vec::new() }
    }

    /// The error of an engine with no good build (status 500): the first 20 errors. `message` has the place and the
    /// text of the first error and the count of the others, because the iOS red screen shows only `message`. A file
    /// name that is not relative to the app is left out.
    #[must_use]
    pub fn build_failed(errors: &[Diagnostic], app: &Path) -> BundleErrorBody {
        let items: Vec<BundleErrorItem> = errors.iter().take(MAX_BUNDLE_ERRORS).map(|error| item(error, app)).collect();
        let Some(first) = items.first() else {
            return BundleErrorBody { kind: "build_failed".into(), message: "The build failed".into(), errors: Vec::new() };
        };
        let place = [first.filename.clone(), first.line_number.map(|n| n.to_string()), first.column.map(|n| n.to_string())]
            .into_iter()
            .map_while(|part| part)
            .collect::<Vec<_>>()
            .join(":");
        let mut message = if place.is_empty() { first.description.clone() } else { format!("{place}: {}", first.description) };
        match errors.len() - 1 {
            0 => {}
            1 => message.push_str(" (and 1 more error)"),
            more => message.push_str(&format!(" (and {more} more errors)")),
        }
        BundleErrorBody { kind: errors[0].code.clone(), message, errors: items }
    }
}

/// One error of the JSON error: the diagnostic's text and place, with no path of the machine (Review 13, item 5). A file
/// in `app` is relative to it; another absolute file, or a relative one with `..`, is left out. The text has the same
/// rule ([`without_paths`]).
fn item(diagnostic: &Diagnostic, app: &Path) -> BundleErrorItem {
    let filename = diagnostic.file.as_deref().and_then(|file| {
        let root = app.display().to_string();
        // A Windows form (a drive letter, a UNC path) is absolute too, on each host.
        let file = if path_start(file) || Path::new(file).is_absolute() {
            ['/', '\\'].iter().find_map(|separator| file.strip_prefix(&format!("{root}{separator}")))?
        } else {
            file
        };
        let relative = Path::new(file);
        let inside = relative.components().all(|part| matches!(part, std::path::Component::Normal(_)));
        (inside && relative.components().next().is_some()).then(|| relative.to_string_lossy().into_owned())
    });
    let number = |n: Option<usize>| n.map(|n| u32::try_from(n).unwrap_or(u32::MAX));
    BundleErrorItem {
        description: without_paths(&diagnostic.message, app),
        filename,
        line_number: number(diagnostic.line),
        column: number(diagnostic.column),
    }
}

/// The characters that end a path in the text of an error.
const PATH_END: &str = ")]}\"'`,;<>|";

/// Whether `rest` starts with an absolute path: `/` and one more character of a path, `\\` (a UNC path), a drive
/// letter with `:\` or `:/`, or `~/` (the home directory).
fn path_start(rest: &str) -> bool {
    let is_part = |byte: &u8| !byte.is_ascii_whitespace() && !PATH_END.as_bytes().contains(byte);
    match rest.as_bytes() {
        [b'/' | b'~', b'/', ..] => true,
        [b'/', next, ..] => is_part(next),
        [b'\\', b'\\', next, ..] => is_part(next),
        [drive, b':', b'/' | b'\\', ..] => drive.is_ascii_alphabetic(),
        _ => false,
    }
}

/// `text` with each path in `app` relative to the app, and each other absolute path as `<path>` (Review 14, item 3).
/// An absolute path is one of [`path_start`] where no letter, digit or one of `._-~/\` is before it (so `a/b` and `1/2`
/// stay), up to a space or one of [`PATH_END`]. Then each place of the home directory that is left (a path in a word)
/// becomes `<path>` too.
fn without_paths(text: &str, app: &Path) -> String {
    let root = app.display().to_string();
    let mut text = text.to_string();
    for separator in ['/', '\\'] {
        text = text.replace(&format!("{root}{separator}"), "");
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    let mut before: Option<char> = None;
    while let Some(c) = rest.chars().next() {
        let starts_word = before.is_none_or(|b| !(b.is_alphanumeric() || "._-~/\\".contains(b)));
        if starts_word && path_start(rest) {
            let end = rest.find(|c: char| c.is_whitespace() || PATH_END.contains(c)).unwrap_or(rest.len());
            out.push_str("<path>");
            before = rest[..end].chars().last();
            rest = &rest[end..];
            continue;
        }
        out.push(c);
        before = Some(c);
        rest = &rest[c.len_utf8()..];
    }
    for home in ["HOME", "USERPROFILE"].iter().filter_map(std::env::var_os) {
        let home = home.to_string_lossy().trim_end_matches(['/', '\\']).to_string();
        // A home of one part (`/`, `C:`) would match each path.
        if home.len() > 3 {
            out = out.replace(&home, "<path>");
        }
    }
    out
}

/// What a bundle request gets.
#[derive(Debug, Clone)]
pub enum BundleAnswer {
    /// The bundle: the head line of this answer, then the lowered text of the build.
    Code {
        /// The head line (`head_line`), with its line end.
        head: String,
        /// The lowered text.
        text: Arc<str>,
    },
    /// The JSON error with its status.
    Error {
        /// The status of the answer.
        status: StatusCode,
        /// The body.
        body: BundleErrorBody,
    },
}

/// The bytes of a shared text, with no copy.
pub(crate) struct SharedText(pub(crate) Arc<str>);

impl AsRef<[u8]> for SharedText {
    fn as_ref(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

/// The plain answer.
#[must_use]
pub fn plain(answer: BundleAnswer) -> Response {
    let (status, content_type, body) = match answer {
        BundleAnswer::Code { head, text } => {
            let parts = [Bytes::from(head), Bytes::from_owner(SharedText(text))];
            let body = Body::from_stream(futures_util::stream::iter(parts.map(Ok::<_, std::convert::Infallible>)));
            (StatusCode::OK, "application/javascript; charset=utf-8", body)
        }
        BundleAnswer::Error { status, body } => (status, "application/json", Body::from(error_json(&body))),
    };
    let mut response = Response::new(body);
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    guard::protect(headers);
    response
}

/// The JSON text of an error body.
pub(crate) fn error_json(body: &BundleErrorBody) -> String {
    // The body has only texts, numbers and lists: it always serializes.
    serde_json::to_string(body).unwrap_or_default()
}

/// The paths that always answer 404 (spec 7, the last row).
#[must_use]
pub fn is_refused_path(path: &str) -> bool {
    REFUSED.iter().any(|refused| path.strip_prefix(refused).is_some_and(|rest| rest.is_empty() || rest.starts_with('/')))
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn body_text(response: Response) -> String {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    fn header_of<'a>(response: &'a Response, name: &str) -> &'a str {
        response.headers().get(name).and_then(|value| value.to_str().ok()).unwrap_or_default()
    }

    #[test]
    fn is_bundle_path_reads_the_last_segment() {
        for path in ["/index.bundle", "/.expo/.virtual-metro-entry.bundle", "/a/b.bundle"] {
            assert!(is_bundle_path(path), "{path}");
        }
        for path in ["/index.bundle.map", "/bundle", "/index.bundlex", "/x.bundle/y", "/", ""] {
            assert!(!is_bundle_path(path), "{path}");
        }
    }

    #[test]
    fn query_platform_reads_one_platform() {
        assert_eq!(query_platform(Some("platform=ios&dev=true")), Some(Ok(Platform::Ios)));
        assert_eq!(query_platform(Some("dev=true&platform=android&minify=false")), Some(Ok(Platform::Android)));
        for query in
            ["platform=web", "platform=", "platform=../ios", "platform=IOS", "platform=ios&platform=android", "platform=ios&platform=ios"]
        {
            assert!(matches!(query_platform(Some(query)), Some(Err(_))), "{query}");
        }
        assert_eq!(query_platform(Some("dev=true")), None);
        assert_eq!(query_platform(Some("")), None);
        assert_eq!(query_platform(None), None);
        // A key that only starts with `platform` is another key.
        assert_eq!(query_platform(Some("platforms=ios")), None);
    }

    #[tokio::test]
    async fn the_plain_answer_is_javascript_with_the_head_line_first() {
        let head = "var __FERROBASE_DEV__={\"build\":3};\n".to_string();
        let response = plain(BundleAnswer::Code { head: head.clone(), text: Arc::from("// notice\nprint(1);\n") });
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(header_of(&response, "content-type"), "application/javascript; charset=utf-8");
        assert_eq!(header_of(&response, "cache-control"), "no-store");
        assert_eq!(header_of(&response, "cross-origin-resource-policy"), "same-origin");
        assert_eq!(header_of(&response, "x-content-type-options"), "nosniff");
        assert_eq!(body_text(response).await, format!("{head}// notice\nprint(1);\n"));
    }

    #[tokio::test]
    async fn an_error_answer_is_json_with_its_status() {
        for (status, body) in [
            (StatusCode::BAD_REQUEST, BundleErrorBody::bad_platform(Some("web"))),
            (StatusCode::NOT_FOUND, BundleErrorBody::no_engine(Platform::Android)),
            (StatusCode::INTERNAL_SERVER_ERROR, BundleErrorBody::build_failed(&[Diagnostic::new("parse_error", "bad")], Path::new(APP))),
        ] {
            let response = plain(BundleAnswer::Error { status, body: body.clone() });
            assert_eq!(response.status(), status);
            assert_eq!(header_of(&response, "content-type"), "application/json");
            assert_eq!(header_of(&response, "cache-control"), "no-store");
            assert_eq!(header_of(&response, "x-content-type-options"), "nosniff");
            let text = body_text(response).await;
            assert_eq!(serde_json::from_str::<serde_json::Value>(&text).unwrap(), serde_json::to_value(&body).unwrap());
        }
        let body = BundleErrorBody::bad_platform(Some("web"));
        assert_eq!(body.kind, "bad_platform");
        assert!(body.message.contains("web") && body.message.contains("ios") && body.message.contains("android"), "{}", body.message);
        let none = BundleErrorBody::bad_platform(None);
        assert_eq!(none.kind, "bad_platform");
        assert!(none.message.contains("platform"), "{}", none.message);
        // A long value is cut: the answer does not repeat what a client sent at any length.
        let long = BundleErrorBody::bad_platform(Some(&"x".repeat(10_000)));
        assert!(long.message.len() < 200, "{}", long.message.len());
    }

    #[test]
    fn a_build_error_body_has_the_file_the_line_and_the_column_relative_to_the_app() {
        let errors = [
            Diagnostic::new("syntax_error", "Unexpected token").in_file("app/index.tsx").at(3, 7),
            Diagnostic::new("unresolved_import", "Could not resolve 'x'").in_file("lib/a.ts"),
            Diagnostic::new("native_transform", "no file"),
            Diagnostic::new("syntax_error", "outside").in_file("/Users/someone/other/index.tsx").at(1, 1),
        ];
        let body = BundleErrorBody::build_failed(&errors, Path::new(APP));
        assert_eq!(body.kind, "syntax_error");
        assert_eq!(body.message, "app/index.tsx:3:7: Unexpected token (and 3 more errors)");
        assert_eq!(
            serde_json::to_value(&body).unwrap(),
            serde_json::json!({
                "type": "syntax_error",
                "message": "app/index.tsx:3:7: Unexpected token (and 3 more errors)",
                "errors": [
                    { "description": "Unexpected token", "filename": "app/index.tsx", "lineNumber": 3, "column": 7 },
                    { "description": "Could not resolve 'x'", "filename": "lib/a.ts" },
                    { "description": "no file" },
                    { "description": "outside", "lineNumber": 1, "column": 1 },
                ],
            })
        );
        let one = BundleErrorBody::build_failed(&errors[1..2], Path::new(APP));
        assert_eq!(one.message, "lib/a.ts: Could not resolve 'x'");
        let none = BundleErrorBody::build_failed(&[], Path::new(APP));
        assert_eq!((none.kind.as_str(), none.errors.len()), ("build_failed", 0));
    }

    /// The app of the tests of the error body.
    const APP: &str = "/Users/someone/app";

    /// Review 13, item 5: the text of an error (its `description`, and so the `message`) has the same rule as its file:
    /// a path in the app becomes relative to the app, and any other absolute path is removed. A file in the app is
    /// relative to it; a file outside the app is left out.
    #[test]
    fn the_text_of_an_error_names_no_path_of_the_machine() {
        let errors = [
            Diagnostic::new("unresolved_import", "/Users/someone/app/lib/a.ts: cannot read /Users/someone/.ssh/id (see `/etc/hosts`)")
                .in_file("/Users/someone/app/lib/a.ts")
                .at(2, 1),
            Diagnostic::new("x", "from '/private/tmp/z.js', and (/opt/y) and a/b and 1/2").in_file("../outside.ts"),
            Diagnostic::new("x", "/Users/someone/application/x.ts and /Users/someone/app").in_file("/Users/someone/application/x.ts"),
        ];
        let body = BundleErrorBody::build_failed(&errors, Path::new(APP));
        let text = serde_json::to_string(&body).unwrap();
        for path in ["/Users", "/etc", "/private", "/opt", ".ssh"] {
            assert!(!text.contains(path), "{path} in {text}");
        }
        assert_eq!(body.errors[0].filename.as_deref(), Some("lib/a.ts"));
        assert_eq!(body.errors[0].description, "lib/a.ts: cannot read <path> (see `<path>`)");
        assert_eq!(body.message, "lib/a.ts:2:1: lib/a.ts: cannot read <path> (see `<path>`) (and 2 more errors)");
        assert_eq!(body.errors[1].filename, None);
        assert_eq!(body.errors[1].description, "from '<path>', and (<path>) and a/b and 1/2");
        assert_eq!(body.errors[2].filename, None);
        assert_eq!(body.errors[2].description, "<path> and <path>");
    }

    /// Carried item 6 of Task 14: a Windows path (a drive letter with `\` or `/`, a UNC path) is a path of the machine
    /// too; a path in a Windows app directory becomes relative to it.
    #[test]
    fn a_windows_path_in_an_error_is_removed() {
        let app = Path::new(r"C:\Users\someone\app");
        let errors = [Diagnostic::new(
            "x",
            r"C:\Users\someone\app\lib\a.ts: cannot read C:\Users\someone\.ssh\id and (d:/secret/x.txt) and '\\server\share\f' and C:relative",
        )];
        let body = BundleErrorBody::build_failed(&errors, app);
        assert_eq!(body.errors[0].description, r"lib\a.ts: cannot read <path> and (<path>) and '<path>' and C:relative");
        for path in ["Users", "secret", "server"] {
            assert!(!body.message.contains(path), "{path} in {}", body.message);
        }
    }

    /// Review 14, item 3: the reviewer's texts. A path after `,`, `>`, `:` and in a URL is removed, a Windows file name
    /// outside the app is left out, and a relative path stays.
    #[test]
    fn a_path_anywhere_in_the_text_is_removed() {
        let app = Path::new(APP);
        let rows = [
            ("Could not resolve 'x' in /Users/someone/app/app/index.tsx", "Could not resolve 'x' in app/index.tsx"),
            ("a,/Users/other/secret.ts b", "a,<path> b"),
            ("at <anonymous>/Users/other/s.ts and file:///Users/other/t.ts and ~/x", "at <anonymous><path> and file:<path> and <path>"),
            ("x=/Users/other/a:2 and a/b and 1/2 and / and C:\\Users\\other\\s.ts", "x=<path> and a/b and 1/2 and / and <path>"),
        ];
        for (text, expected) in rows {
            let body = BundleErrorBody::build_failed(&[Diagnostic::new("x", text)], app);
            assert_eq!(body.errors[0].description, expected, "{text}");
        }
        let files = [
            ("C:\\Users\\other\\s.ts", None),
            ("\\\\server\\share\\s.ts", None),
            ("/Users/someone/application/x.ts", None),
            ("/Users/someone/app/lib/a.ts", Some("lib/a.ts")),
            ("./lib/../../out.ts", None),
        ];
        for (file, expected) in files {
            let body = BundleErrorBody::build_failed(&[Diagnostic::new("x", "m").in_file(file)], app);
            assert_eq!(body.errors[0].filename.as_deref(), expected, "{file}");
        }
    }

    #[test]
    fn no_engine_names_the_flag() {
        for (platform, flag) in [(Platform::Ios, "--native ios"), (Platform::Android, "--native android")] {
            let body = BundleErrorBody::no_engine(platform);
            assert_eq!(body.kind, "native_dev_disabled");
            assert!(body.message.contains(flag), "{}", body.message);
        }
    }

    #[test]
    fn more_than_20_errors_are_cut() {
        let errors: Vec<Diagnostic> = (0..23).map(|n| Diagnostic::new("syntax_error", format!("error {n}"))).collect();
        let body = BundleErrorBody::build_failed(&errors, Path::new(APP));
        assert_eq!(body.errors.len(), 20);
        assert_eq!(body.errors[19].description, "error 19");
        assert_eq!(body.message, "error 0 (and 22 more errors)");
    }

    #[test]
    fn is_refused_path_has_the_last_row_of_spec_7() {
        for base in ["/open-stack-frame", "/open-url", "/open-debugger", "/inspector", "/json", "/debugger-frontend", "/ota/v1"] {
            assert!(is_refused_path(base), "{base}");
            assert!(is_refused_path(&format!("{base}/x/y")), "{base}/x/y");
        }
        assert!(is_refused_path("/inspector/device"));
        assert!(is_refused_path("/ota/v1/manifest"));
        for path in ["/assets/x.png", "/status", "/index.bundle", "/jsonx", "/inspectors", "/ota/v2/manifest", "/ota", "/"] {
            assert!(!is_refused_path(path), "{path}");
        }
    }
}
