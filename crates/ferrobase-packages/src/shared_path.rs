//! The shared paths of a Rust package (plan dav-1c, rulings 3 and 4; spec 8.5).

use std::sync::Arc;

/// The predicate of a shared path: true when the request goes to the package. It sees the method and the headers only (no
/// body, no peer, no path), and it must not block.
pub type SharedPredicate = Arc<dyn Fn(&axum::http::Method, &axum::http::HeaderMap) -> bool + Send + Sync>;

/// A top-level path that a Rust package claims from its data, shared with the web shell (spec 8.5). A request to the
/// path goes to the package only when `predicate` is true; other requests go on to the web shell. The binary removes dot
/// segments (also `%2e`) from a request path before the match; an encoded `/` (`%2f`) stays encoded, so it does not
/// separate two segments.
#[derive(Clone)]
pub struct SharedPath {
    /// The path. The binary checks it as it checks a declared top-level path.
    pub path: String,
    /// Which requests to the path go to the package.
    pub predicate: SharedPredicate,
}
