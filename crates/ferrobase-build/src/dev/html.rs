//! The `index.html` of dev mode, and the page of a start with no good build (spec 9, the row "HTML"; spec 13).

use super::REFRESH_PATH;
use crate::web::HTML_HEAD;

/// The element that loads the shell part of the dev client.
const SHELL_SCRIPT: &str = "<script src=\"/__ferrobase/dev/client.js\"></script>\n";

/// The page of a good build: the globals of One, a `meta name="ferrobase-dev"` with `content="<session> <build>"`, the
/// stylesheet link (with the attribute `data-ferrobase-dev`), the shell script `/__ferrobase/dev/client.js`, with
/// `refresh` the refresh script ([`REFRESH_PATH`]), then the entry. The shell is a classic script, so it runs before
/// the modules; module scripts run in the order of the document, so the refresh script runs before each chunk of the
/// entry (spec 22, the blocker fix of Task 30).
#[must_use]
pub fn dev_index_html(entry: &str, stylesheet: Option<&str>, session: &str, build: u64, refresh: bool) -> String {
    let link =
        stylesheet.map_or_else(String::new, |href| format!("<link rel=\"stylesheet\" href=\"{}\" data-ferrobase-dev>\n", escape(href)));
    let refresh = if refresh { format!("<script type=\"module\" src=\"{REFRESH_PATH}\"></script>\n") } else { String::new() };
    format!(
        "{HTML_HEAD}{}{link}{SHELL_SCRIPT}{refresh}<script type=\"module\" src=\"/{}\"></script>\n</head><body></body></html>\n",
        meta(session, build),
        escape(entry)
    )
}

/// The page of a start with no good build: the `meta` and the shell script only. The shell shows the overlay.
#[must_use]
pub fn dev_shell_html(session: &str, build: u64) -> String {
    format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n{}{SHELL_SCRIPT}</head><body></body></html>\n",
        meta(session, build)
    )
}

/// The element that gives the shell the session and the build number of the page.
fn meta(session: &str, build: u64) -> String {
    format!("<meta name=\"ferrobase-dev\" content=\"{} {build}\">\n", escape(session))
}

/// `text` as the value of an HTML attribute in double quotes.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The blocker of Task 30 (ruling, spec 22): with Fast Refresh, a module script of the refresh runtime comes before the
    /// entry, so React's hook exists before any chunk loads React DOM; with no Fast Refresh there is none.
    #[test]
    fn the_refresh_script_is_before_the_entry_only_with_fast_refresh() {
        let script = format!(r#"<script type="module" src="{REFRESH_PATH}"></script>"#);
        let html = dev_index_html("assets/entry.js", None, "s1", 7, true);
        let refresh = html.find(&script).unwrap_or_else(|| panic!("no refresh script: {html}"));
        let shell = html.find(r#"<script src="/__ferrobase/dev/client.js"></script>"#).unwrap();
        let entry = html.find(r#"<script type="module" src="/assets/entry.js"></script>"#).unwrap();
        assert!(shell < refresh && refresh < entry, "{html}");
        assert!(!dev_index_html("assets/entry.js", None, "s1", 7, false).contains(REFRESH_PATH));
        assert!(!dev_shell_html("s1", 7).contains(REFRESH_PATH));
    }

    #[test]
    fn the_shell_script_is_before_the_entry_and_the_meta_has_the_session_and_the_build() {
        let html = dev_index_html("assets/entry.js", Some("/__ferrobase/dev/styles.css?v=1"), "s1", 7, false);
        let meta = html.find(r#"<meta name="ferrobase-dev" content="s1 7">"#).unwrap();
        let globals = html.find("__one_server_context__").unwrap();
        let link = html.find(r#"<link rel="stylesheet" href="/__ferrobase/dev/styles.css?v=1" data-ferrobase-dev>"#).unwrap();
        let shell = html.find(r#"<script src="/__ferrobase/dev/client.js"></script>"#).unwrap();
        let entry = html.find(r#"<script type="module" src="/assets/entry.js"></script>"#).unwrap();
        assert!(globals < meta && meta < link && link < shell && shell < entry, "{html}");
        assert!(html.starts_with("<!DOCTYPE html>") && html.ends_with("</html>\n"), "{html}");
        // No stylesheet, no link.
        assert!(!dev_index_html("assets/entry.js", None, "s1", 7, false).contains("<link"));
    }

    #[test]
    fn a_session_text_is_escaped() {
        let html = dev_index_html("assets/entry.js", None, "a\"><script>", 3, false);
        assert_eq!(
            html.matches("<script").count(),
            dev_index_html("assets/entry.js", None, "s", 3, false).matches("<script").count(),
            "{html}"
        );
        assert!(html.contains(r#"content="a&quot;&gt;&lt;script&gt; 3""#), "{html}");
        let html = dev_index_html("assets/a\"b.js", Some("/x\"><script>"), "s", 3, false);
        assert!(html.contains(r#"src="/assets/a&quot;b.js""#) && html.contains(r#"href="/x&quot;&gt;&lt;script&gt;""#), "{html}");
    }

    #[test]
    fn the_shell_page_has_no_entry() {
        let html = dev_shell_html("s2", 4);
        assert!(html.contains(r#"<meta name="ferrobase-dev" content="s2 4">"#), "{html}");
        assert!(html.contains(r#"<script src="/__ferrobase/dev/client.js"></script>"#), "{html}");
        assert_eq!(html.matches("<script").count(), 1, "{html}");
        assert!(!html.contains("<link") && !html.contains("assets/"), "{html}");
        assert!(html.find("ferrobase-dev").unwrap() < html.find("client.js").unwrap(), "{html}");
    }
}
