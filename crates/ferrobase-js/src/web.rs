//! The web script of server code (plan 3b, Task 4): the JS files of `web/`, which define the web globals (`URL`,
//! `URLSearchParams`, `Event`, `EventTarget`, `AbortSignal`, `AbortController`, the timers, `structuredClone`, `atob` and
//! `btoa`; later tasks add streams, `Blob`, `Headers`, `Request`, `Response`, `crypto.subtle` and `fetch`).
//!
//! The files are part of the module `ferrobase:server`: they use its captured intrinsics and helpers, so the engine
//! declares `server_module.js` and then [`SCRIPT`] as one module text ([`server_module`]).

/// The files of the web script, in the order that they run: `prelude.js` captures the intrinsics, and each later file
/// may use the ones before it. Tasks 5, 6 and 7 add `streams.js`, `blob.js`, `body.js`, `request.js`, `subtle.js` and
/// `fetch.js` after `base64.js`.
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
);

/// The text of the module `ferrobase:server`: the JS half of the server module, then the web script.
pub(crate) fn server_module() -> String {
    format!("{}\n{SCRIPT}", include_str!("server_module.js"))
}

#[cfg(test)]
mod tests {
    use super::{SCRIPT, server_module};

    #[test]
    fn the_module_text_is_the_server_module_then_the_script() {
        assert!(server_module().ends_with(SCRIPT));
    }
}
