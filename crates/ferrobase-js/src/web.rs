//! The web script of server code (plan 3b, Task 4): the JS files of `web/`, which define the web globals (`URL`,
//! `URLSearchParams`, `Event`, `EventTarget`, `AbortSignal`, `AbortController`, the timers, `structuredClone`, `atob` and
//! `btoa`; later tasks add streams, `Blob`, `Headers`, `Request`, `Response`, `crypto.subtle` and `fetch`).
//!
//! The files are part of the module `ferrobase:server`: they use its captured intrinsics and helpers, so the engine
//! declares `server_module.js` and then [`SCRIPT`] as one module text ([`runtime_module`]).

/// The files of the web script, in the order that they run: `prelude.js` captures the intrinsics, and each later file
/// may use the ones before it: `streams.js` (the body streams) and `pipes.js` (`WritableStream`, `TransformStream`)
/// before `blob.js`, `body.js` (`Headers`, the body mixin) and `request.js`; `subtle.js` (`crypto.subtle`), `fetch.js` (`fetch`, which uses `Request` and `Response`) and
/// `files.js` (`files` of server code, which uses the streams and the body helpers) and `route.js` (the `Request` and
/// the answer of a route call) come last, then `listener.js` (the context of a listener call, which uses `route.js`).
pub(crate) const SCRIPT: &str = concat!(
    include_str!("web/prelude.js"),
    "\n",
    include_str!("web/dom.js"),
    "\n",
    include_str!("web/timers.js"),
    "\n",
    include_str!("web/url.js"),
    "\n",
    include_str!("web/clone.js"),
    "\n",
    include_str!("web/base64.js"),
    "\n",
    include_str!("web/streams.js"),
    "\n",
    include_str!("web/pipes.js"),
    "\n",
    include_str!("web/blob.js"),
    "\n",
    include_str!("web/body.js"),
    "\n",
    include_str!("web/request.js"),
    "\n",
    include_str!("web/subtle.js"),
    "\n",
    include_str!("web/fetch.js"),
    "\n",
    include_str!("web/files.js"),
    "\n",
    include_str!("web/mail.js"),
    "\n",
    include_str!("web/push.js"),
    "\n",
    include_str!("web/convert.js"),
    "\n",
    include_str!("web/route.js"),
    "\n",
    include_str!("web/listener.js"),
);

/// The text of the module `ferrobase:runtime`: the JS half of the server module, then the web script. Its one export,
/// `bind`, makes the API of one package.
pub(crate) fn runtime_module() -> String {
    format!("{}\n{SCRIPT}", include_str!("server_module.js"))
}

/// The text of each instance of `ferrobase:server`: the same for each package, with no package name in it (the natives
/// that `bind` takes carry the package).
pub(crate) const INSTANCE_MODULE: &str = include_str!("instance.js");

#[cfg(test)]
mod tests {
    use super::{INSTANCE_MODULE, SCRIPT, runtime_module};

    /// The names that `text` declares at its top level: a line that starts (at column 0, the formatter indents all else)
    /// with `const`, `let`, `var`, `function`, `async function` or `class`, with `export` before. A top-level
    /// destructuring has no one name, so it is a name that this reads as `[` or `{`: the test refuses it.
    fn top_level_names(text: &str) -> Vec<String> {
        let mut names = Vec::new();
        for line in text.lines() {
            let line = line.strip_prefix("export ").unwrap_or(line);
            let line = line.strip_prefix("async ").unwrap_or(line);
            let rest =
                ["const ", "let ", "var ", "function* ", "function ", "class "].iter().find_map(|keyword| line.strip_prefix(keyword));
            let Some(rest) = rest else { continue };
            let name: String = rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '$').collect();
            names.push(if name.is_empty() { rest.chars().take(1).collect() } else { name });
        }
        names
    }

    /// The names that two of `files` (name, text) declare, as `name: first, second`.
    fn duplicate_names(files: &[(&str, &str)]) -> Vec<String> {
        let mut places: std::collections::BTreeMap<String, Vec<&str>> = std::collections::BTreeMap::new();
        for (file, text) in files {
            for name in top_level_names(text) {
                places.entry(name).or_default().push(file);
            }
        }
        places.into_iter().filter(|(_, files)| files.len() > 1).map(|(name, files)| format!("{name}: {}", files.join(", "))).collect()
    }

    #[test]
    fn the_module_text_is_the_server_module_then_the_script() {
        assert!(runtime_module().ends_with(SCRIPT));
    }

    /// The names that the instance module exports (`export const <name> =`).
    fn instance_exports() -> Vec<String> {
        INSTANCE_MODULE
            .lines()
            .filter_map(|line| line.strip_prefix("export const "))
            .map(|rest| rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect())
            .collect()
    }

    /// The names of the object that `bind` returns: the keys at 8 spaces of indent, after the `__proto__` line.
    fn api_keys() -> Vec<String> {
        let text = include_str!("server_module.js");
        let start = text.find("export function bind()").unwrap_or(0);
        let body = &text[start..];
        let body = &body[..body.find("\n}\n").unwrap_or(body.len())];
        let body = &body[body.find("return ObjectFreeze({").unwrap_or(0)..];
        body.lines()
            .filter_map(|line| line.strip_prefix("        "))
            .filter(|rest| rest.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_'))
            .map(|rest| rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect::<String>())
            .filter(|name| name != "__proto__")
            .collect()
    }

    /// R6: the instance exports what `bind` returns, name for name, and nothing is bound twice or left out.
    #[test]
    fn the_instance_exports_equal_the_api() {
        let exports = instance_exports();
        let keys = api_keys();
        assert!(keys.len() > 10, "the keys of bind were not found: {keys:?}");
        assert_eq!(exports, keys);
        let mut sorted = exports.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), exports.len(), "a name twice: {exports:?}");
        assert!(!INSTANCE_MODULE.contains("globalThis"), "the instance reads no global");
    }

    #[test]
    fn a_name_that_two_files_declare_is_found() {
        let a = "const one = 1\nfunction two() {}\n    const nested = 1\nexport async function three() {}\nclass Four {}\nlet five = 5, six = 6\n";
        assert_eq!(top_level_names(a), ["one", "two", "three", "Four", "five"]);
        let b = "const one = 2\nclass Seven {}\n";
        assert_eq!(duplicate_names(&[("a.js", a), ("b.js", b)]), ["one: a.js, b.js"]);
        assert_eq!(duplicate_names(&[("a.js", a), ("c.js", "const eight = 8\n")]), Vec::<String>::new());
        assert_eq!(duplicate_names(&[("a.js", "const x = 1\nlet x = 2\n")]), ["x: a.js, a.js"]);
    }

    /// A duplicate top-level binding is a `SyntaxError` of the whole module, which no test of a global would name. This
    /// finds it at build time: each file of the web script and the server module share one module scope.
    #[test]
    fn no_two_files_of_the_module_declare_the_same_name() {
        let files = [
            ("server_module.js", include_str!("server_module.js")),
            ("web/prelude.js", include_str!("web/prelude.js")),
            ("web/dom.js", include_str!("web/dom.js")),
            ("web/timers.js", include_str!("web/timers.js")),
            ("web/url.js", include_str!("web/url.js")),
            ("web/clone.js", include_str!("web/clone.js")),
            ("web/base64.js", include_str!("web/base64.js")),
            ("web/streams.js", include_str!("web/streams.js")),
            ("web/blob.js", include_str!("web/blob.js")),
            ("web/body.js", include_str!("web/body.js")),
            ("web/request.js", include_str!("web/request.js")),
            ("web/subtle.js", include_str!("web/subtle.js")),
            ("web/fetch.js", include_str!("web/fetch.js")),
            ("web/files.js", include_str!("web/files.js")),
            ("web/mail.js", include_str!("web/mail.js")),
            ("web/push.js", include_str!("web/push.js")),
            ("web/convert.js", include_str!("web/convert.js")),
            ("web/route.js", include_str!("web/route.js")),
            ("web/listener.js", include_str!("web/listener.js")),
        ];
        assert_eq!(duplicate_names(&files), Vec::<String>::new());
        let joined: String = files.iter().map(|(_, text)| *text).collect();
        assert!(top_level_names(&joined).iter().all(|name| name != "[" && name != "{"), "a top-level destructuring has no one name");
    }
}
