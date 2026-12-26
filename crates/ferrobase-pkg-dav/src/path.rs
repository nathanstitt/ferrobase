//! The paths of the DAV tree (spec 10.1) and their hrefs. The core gives the path with its dot segments removed and `%2f`
//! still encoded, so [`parse`] splits the path on `/` first and then percent-decodes each segment.

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};

/// The root that the client used: `/dav` or an alias (spec 10.3). Each href of an answer starts with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Root(pub String);

/// A parsed DAV path (spec 10.1). Each text is a decoded segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DavPath {
    /// `/dav/`: the context root.
    Context,
    /// `/dav/principals/`: the principal collection (RFC 3744 5.8). It lists only the principal of the signed-in user.
    Principals,
    /// `/dav/principals/<user>/`.
    Principal {
        /// The user id of the path.
        user: String,
    },
    /// `/dav/cal/<user>/`.
    CalHome {
        /// The user id of the path.
        user: String,
    },
    /// `/dav/card/<user>/`.
    CardHome {
        /// The user id of the path.
        user: String,
    },
    /// `/dav/files/<user>/`.
    FileHome {
        /// The user id of the path.
        user: String,
    },
    /// `/dav/cal/<user>/<entry>/<parent>/`.
    Calendar {
        /// The user id of the path.
        user: String,
        /// The name of the `dav.calendars` entry.
        entry: String,
        /// The id of the calendar row.
        parent: String,
    },
    /// `/dav/cal/<user>/<entry>/<parent>/<href>`.
    CalObject {
        /// The user id of the path.
        user: String,
        /// The name of the `dav.calendars` entry.
        entry: String,
        /// The id of the calendar row.
        parent: String,
        /// The resource name of the object.
        href: String,
    },
    /// `/dav/cal/<user>/inbox/`.
    Inbox {
        /// The user id of the path.
        user: String,
    },
    /// `/dav/cal/<user>/inbox/<name>`.
    InboxItem {
        /// The user id of the path.
        user: String,
        /// The resource name of the item.
        name: String,
    },
    /// `/dav/cal/<user>/outbox/`.
    Outbox {
        /// The user id of the path.
        user: String,
    },
    /// `/dav/card/<user>/<entry>/<parent>/`.
    Book {
        /// The user id of the path.
        user: String,
        /// The name of the `dav.addressbooks` entry.
        entry: String,
        /// The id of the address-book row.
        parent: String,
    },
    /// `/dav/card/<user>/<entry>/<parent>/<href>`.
    Card {
        /// The user id of the path.
        user: String,
        /// The name of the `dav.addressbooks` entry.
        entry: String,
        /// The id of the address-book row.
        parent: String,
        /// The resource name of the contact.
        href: String,
    },
    /// `/dav/files/<user>/<entry>/<name>/…`: the root folder of the entry when `names` is empty.
    Files {
        /// The user id of the path.
        user: String,
        /// The name of the `dav.files` entry.
        entry: String,
        /// The names of the folders and of the file below the root folder of the entry.
        names: Vec<String>,
    },
}

/// The bytes that an href segment keeps as they are: the `pchar` of RFC 3986 (the unreserved characters, the sub-delims,
/// `:` and `@`). Each other byte is percent-encoded.
const SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~')
    .remove(b'!')
    .remove(b'$')
    .remove(b'&')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')')
    .remove(b'*')
    .remove(b'+')
    .remove(b',')
    .remove(b';')
    .remove(b'=')
    .remove(b':')
    .remove(b'@');

/// The root of `path` among `roots`, and the part after it.
fn split_root<'a>(path: &'a str, roots: &[String]) -> Option<(Root, &'a str)> {
    roots.iter().find_map(|root| {
        let rest = path.strip_prefix(root.as_str())?;
        (rest.is_empty() || rest.starts_with('/')).then(|| (Root(root.clone()), rest))
    })
}

/// True when `path` is one of `roots` or lies below one of them: a path of the DAV tree, which [`parse`] may still refuse
/// for a bad segment.
#[must_use]
pub fn has_root(path: &str, roots: &[String]) -> bool {
    split_root(path, roots).is_some()
}

/// The decoded text of one segment; `None` for a segment that is empty, `.` or `..`, that holds `/` or NUL after the
/// decode, or that is not UTF-8.
fn decode(segment: &str) -> Option<String> {
    let text = percent_decode_str(segment).decode_utf8().ok()?;
    if text.is_empty() || text == "." || text == ".." || text.contains('/') || text.contains('\0') {
        return None;
    }
    Some(text.into_owned())
}

/// True when `name` can be the name of a row in a folder (spec 13.3): the name check of the files service, and a name
/// that is one path segment (no `/`, not `.` or `..`).
#[must_use]
pub fn is_valid_name(name: &str) -> bool {
    ferrobase_data::files::check_name(name).is_ok() && !name.contains('/') && name != "." && name != ".."
}

/// The root and the parsed path of `path`; `None` for a path that is not in the tree of spec 10.1 below one of `roots`.
/// A `/` at the end does not change the result.
#[must_use]
pub fn parse(path: &str, roots: &[String]) -> Option<(Root, DavPath)> {
    let (root, rest) = split_root(path, roots)?;
    if rest.contains("//") {
        return None;
    }
    let rest = rest.strip_prefix('/').unwrap_or(rest);
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    let segments: Vec<String> = if rest.is_empty() { Vec::new() } else { rest.split('/').map(decode).collect::<Option<_>>()? };
    let parts: Vec<&str> = segments.iter().map(String::as_str).collect();
    let owned = |text: &str| text.to_string();
    let parsed = match parts.as_slice() {
        [] => DavPath::Context,
        ["principals"] => DavPath::Principals,
        ["principals", user] => DavPath::Principal { user: owned(user) },
        ["cal", user] => DavPath::CalHome { user: owned(user) },
        ["cal", user, "inbox"] => DavPath::Inbox { user: owned(user) },
        ["cal", user, "inbox", name] => DavPath::InboxItem { user: owned(user), name: owned(name) },
        ["cal", user, "outbox"] => DavPath::Outbox { user: owned(user) },
        // `inbox` and `outbox` are no entry name (the registry check refuses them).
        ["cal", _, "inbox" | "outbox", ..] => return None,
        ["cal", user, entry, parent] => DavPath::Calendar { user: owned(user), entry: owned(entry), parent: owned(parent) },
        ["cal", user, entry, parent, href] => {
            DavPath::CalObject { user: owned(user), entry: owned(entry), parent: owned(parent), href: owned(href) }
        }
        ["card", user] => DavPath::CardHome { user: owned(user) },
        ["card", user, entry, parent] => DavPath::Book { user: owned(user), entry: owned(entry), parent: owned(parent) },
        ["card", user, entry, parent, href] => {
            DavPath::Card { user: owned(user), entry: owned(entry), parent: owned(parent), href: owned(href) }
        }
        ["files", user] => DavPath::FileHome { user: owned(user) },
        ["files", user, entry, names @ ..] => {
            DavPath::Files { user: owned(user), entry: owned(entry), names: names.iter().map(|name| owned(name)).collect() }
        }
        _ => return None,
    };
    Some((root, parsed))
}

/// The href of a parsed path.
pub struct Href;

impl Href {
    /// The percent-encoded href of `path` below `root`. A path that is always a collection ends with `/`; a `Files` path
    /// with names ends with its last name (use [`Href::collection`] for a folder).
    #[must_use]
    pub fn of(root: &Root, path: &DavPath) -> String {
        let (segments, collection) = segments(path);
        let mut href = root.0.clone();
        for segment in &segments {
            href.push('/');
            href.extend(utf8_percent_encode(segment, SEGMENT));
        }
        if collection || segments.is_empty() {
            href.push('/');
        }
        href
    }

    /// The href of `path` as a collection: [`Href::of`] with a `/` at the end.
    #[must_use]
    pub fn collection(root: &Root, path: &DavPath) -> String {
        let mut href = Href::of(root, path);
        if !href.ends_with('/') {
            href.push('/');
        }
        href
    }
}

/// The decoded segments of `path` after the root, and whether the path is always a collection.
fn segments(path: &DavPath) -> (Vec<&str>, bool) {
    match path {
        DavPath::Context => (vec![], true),
        DavPath::Principals => (vec!["principals"], true),
        DavPath::Principal { user } => (vec!["principals", user], true),
        DavPath::CalHome { user } => (vec!["cal", user], true),
        DavPath::CardHome { user } => (vec!["card", user], true),
        DavPath::FileHome { user } => (vec!["files", user], true),
        DavPath::Calendar { user, entry, parent } => (vec!["cal", user, entry, parent], true),
        DavPath::CalObject { user, entry, parent, href } => (vec!["cal", user, entry, parent, href], false),
        DavPath::Inbox { user } => (vec!["cal", user, "inbox"], true),
        DavPath::InboxItem { user, name } => (vec!["cal", user, "inbox", name], false),
        DavPath::Outbox { user } => (vec!["cal", user, "outbox"], true),
        DavPath::Book { user, entry, parent } => (vec!["card", user, entry, parent], true),
        DavPath::Card { user, entry, parent, href } => (vec!["card", user, entry, parent, href], false),
        DavPath::Files { user, entry, names } => {
            let mut list = vec!["files", user.as_str(), entry.as_str()];
            list.extend(names.iter().map(String::as_str));
            (list, names.is_empty())
        }
    }
}
