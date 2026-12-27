//! The routes of server code (ruling 4, 5 and 32 of part 3b): the path patterns that `routes.get` and its kin register, and
//! the table that finds the route of a request.
//!
//! A pattern has literal segments, `:name` segments and one last `*name` segment. At each segment a literal wins over
//! `:name`, which wins over `*name`. The table is a tree for each method; a walk visits each node at most one time, so
//! the back-tracking costs at most the number of nodes.
use std::collections::BTreeMap;
use std::sync::Arc;

use crate::pool::RouteHold;

/// The most segments of a pattern.
pub const MAX_ROUTE_SEGMENTS: usize = 32;

/// The longest pattern, in bytes.
pub const MAX_ROUTE_PATH_BYTES: usize = 256;

/// The longest literal segment, in characters.
const MAX_LITERAL: usize = 64;

/// The longest parameter name, in characters.
const MAX_NAME: usize = 32;

/// The methods that a route registers (ruling 32: `HEAD` is served by `Get`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RouteMethod {
    /// `routes.get`; it also serves `HEAD`.
    Get,
    /// `routes.post`.
    Post,
    /// `routes.put`.
    Put,
    /// `routes.patch`.
    Patch,
    /// `routes.delete`.
    Delete,
}

impl RouteMethod {
    /// The method of the text that `server_module.js` sends: `GET`, `POST`, `PUT`, `PATCH` or `DELETE`.
    #[must_use]
    pub fn of_name(name: &str) -> Option<RouteMethod> {
        match name {
            "GET" => Some(RouteMethod::Get),
            "POST" => Some(RouteMethod::Post),
            "PUT" => Some(RouteMethod::Put),
            "PATCH" => Some(RouteMethod::Patch),
            "DELETE" => Some(RouteMethod::Delete),
            _ => None,
        }
    }

    /// The method in upper case.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            RouteMethod::Get => "GET",
            RouteMethod::Post => "POST",
            RouteMethod::Put => "PUT",
            RouteMethod::Patch => "PATCH",
            RouteMethod::Delete => "DELETE",
        }
    }

    /// The route method that serves the method of a request: `HEAD` reads `Get`; a method that no route registers
    /// (`OPTIONS`, a lower-case text) has none.
    fn of_request(method: &str) -> Option<RouteMethod> {
        if method == "HEAD" { Some(RouteMethod::Get) } else { RouteMethod::of_name(method) }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Segment {
    Literal(String),
    Param(String),
    Rest(String),
}

/// A path pattern below `/api/<package>` (ruling 4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutePattern {
    text: String,
    segments: Vec<Segment>,
}

impl RoutePattern {
    /// Parses `text`: `/` then segments joined by `/`; a literal segment is 1 to 64 characters of `[A-Za-z0-9._~-]`
    /// (not `.` or `..`); `:name` and a last `*name` have a name of `[a-z][A-Za-z0-9_]*`, at most 32 characters, each
    /// name once; at most 32 segments and 256 bytes; `/` alone is the root. A trailing `/` is refused.
    ///
    /// # Errors
    ///
    /// The reason that the text is not a pattern.
    pub fn parse(text: &str) -> Result<RoutePattern, String> {
        if text.len() > MAX_ROUTE_PATH_BYTES {
            return Err(format!("the path is longer than {MAX_ROUTE_PATH_BYTES} bytes"));
        }
        let Some(rest) = text.strip_prefix('/') else {
            return Err("the path must start with `/`".to_string());
        };
        if rest.is_empty() {
            return Ok(RoutePattern { text: text.to_string(), segments: Vec::new() });
        }
        if rest.ends_with('/') {
            return Err("the path must not have a trailing `/`".to_string());
        }
        let parts: Vec<&str> = rest.split('/').collect();
        if parts.len() > MAX_ROUTE_SEGMENTS {
            return Err(format!("the path has more than {MAX_ROUTE_SEGMENTS} segments"));
        }
        let mut segments = Vec::with_capacity(parts.len());
        let mut names: Vec<&str> = Vec::new();
        for (at, part) in parts.iter().enumerate() {
            let last = at + 1 == parts.len();
            let segment = if let Some(name) = part.strip_prefix(':') {
                Segment::Param(parameter_name(name, &mut names)?)
            } else if let Some(name) = part.strip_prefix('*') {
                if !last {
                    return Err("a `*name` segment must be the last segment".to_string());
                }
                Segment::Rest(parameter_name(name, &mut names)?)
            } else {
                Segment::Literal(literal(part)?)
            };
            segments.push(segment);
        }
        Ok(RoutePattern { text: text.to_string(), segments })
    }

    /// The text as registered, for a log line and the span.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// True when the last segment is `*name`.
    #[must_use]
    pub fn has_rest(&self) -> bool {
        matches!(self.segments.last(), Some(Segment::Rest(_)))
    }

    /// The text of the first segment when it is a literal; `None` for the root, a `:name` or a `*name` first segment.
    #[must_use]
    pub fn first_segment(&self) -> Option<&str> {
        match self.segments.first() {
            Some(Segment::Literal(text)) => Some(text),
            _ => None,
        }
    }

    /// True when each literal segment of the pattern is, byte for byte, the segment at its place in `path` (the raw
    /// request path, with its percent forms, split as `RouteTable::find` splits it). A page frame match needs it: the
    /// client router compares raw paths, so `/p/%66orms/x` is another screen than `/p/forms/x` (ruling C12).
    #[must_use]
    pub fn literals_match_raw(&self, path: &str) -> bool {
        let path = path.strip_prefix('/').unwrap_or(path);
        let path = path.strip_suffix('/').unwrap_or(path);
        let mut raw = path.split('/').filter(|_| !path.is_empty());
        self.segments.iter().all(|segment| {
            let part = raw.next();
            match segment {
                Segment::Literal(text) => part == Some(text.as_str()),
                Segment::Param(_) | Segment::Rest(_) => true,
            }
        })
    }
}

/// A parameter name that no earlier segment has; `names` gets it.
fn parameter_name<'a>(name: &'a str, names: &mut Vec<&'a str>) -> Result<String, String> {
    let mut characters = name.chars();
    let valid = name.chars().count() <= MAX_NAME
        && matches!(characters.next(), Some('a'..='z'))
        && characters.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !valid {
        return Err(format!("a parameter name is 1 to {MAX_NAME} characters of `[a-z][A-Za-z0-9_]*`"));
    }
    if names.contains(&name) {
        return Err("a parameter name may be used once".to_string());
    }
    names.push(name);
    Ok(name.to_string())
}

fn literal(part: &str) -> Result<String, String> {
    let valid = !part.is_empty()
        && part.len() <= MAX_LITERAL
        && part.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '~' | '-'));
    if !valid {
        return Err(format!("a literal segment is 1 to {MAX_LITERAL} characters of `[A-Za-z0-9._~-]`"));
    }
    if part == "." || part == ".." {
        return Err("a segment may not be `.` or `..`".to_string());
    }
    Ok(part.to_string())
}

/// One route of the table.
#[derive(Debug, Clone, PartialEq)]
pub struct RouteEntry {
    /// The method of the registration.
    pub method: RouteMethod,
    /// The pattern of the registration.
    pub pattern: RoutePattern,
    /// True when the route takes a request with no signed-in user (`{ public: true }`).
    pub public: bool,
    /// True when the route reads a body of up to 1 GiB, as a stream (`{ stream: true }`).
    pub stream: bool,
    /// The index of the function in the runtime: the order of the registration in the load.
    pub index: usize,
}

#[derive(Debug, Clone, Default, PartialEq)]
struct Node {
    literals: BTreeMap<String, Node>,
    param: Option<Box<Node>>,
    /// The route whose last segment is `*name` at this node.
    rest: Option<RouteEntry>,
    /// The route that ends at this node.
    leaf: Option<RouteEntry>,
}

/// The routes of a generation.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RouteTable {
    tries: BTreeMap<RouteMethod, Node>,
    /// The number of the generation of this table (0 for a table that no pool made); each match carries it.
    generation: u64,
}

/// The answer of a lookup.
#[derive(Debug, Clone, PartialEq)]
pub enum RouteLookup {
    /// The route of the request, and its parameters.
    Found(RouteMatch),
    /// The path has routes, but none for the method (405). `allow` is in the order `GET, HEAD, POST, PUT, PATCH, DELETE`.
    MethodNotAllowed {
        /// The methods of the paths that match.
        allow: Vec<&'static str>,
    },
    /// No route has the path (404).
    NotFound,
    /// A segment is not UTF-8 after its decode, is `.` or `..` there, or is empty (400).
    BadPath,
}

/// The route of a request and the values of its parameters.
#[derive(Debug, Clone, PartialEq)]
pub struct RouteMatch {
    /// The route.
    pub entry: RouteEntry,
    /// Each `:name` and `*name` of the pattern, with its decoded value; a rest is its segments joined with `/`.
    pub params: BTreeMap<String, String>,
    /// The number of the generation whose table gave this match: the call runs on that generation, or the answer is 503
    /// `server_busy` (ruling 31). It comes from the table itself, so it is never a second read of the pool.
    pub generation: u64,
    /// A hold on that generation (`Pool::find_route`): it keeps the threads of the generation until the call takes a
    /// place.
    pub hold: Option<Arc<RouteHold>>,
}

impl RouteTable {
    /// Adds `entry`.
    ///
    /// # Errors
    ///
    /// `route_conflict: GET /notes/:id and GET /notes/:key` when a route of the same method has a pattern of the same
    /// shape (the same literals in the same places, a parameter in the same places, whatever the names); the table
    /// does not change.
    pub fn insert(&mut self, entry: RouteEntry) -> Result<(), String> {
        let method = entry.method;
        let text = entry.pattern.text().to_string();
        self.insert_or_held(entry)
            .map_err(|held| format!("route_conflict: {} {} and {} {text}", held.method.as_str(), held.pattern.text(), method.as_str()))
    }

    /// Adds `entry`, as `insert`.
    ///
    /// # Errors
    ///
    /// A copy of the entry that holds the place of `entry` (the same method and the same shape); the table does not
    /// change.
    pub(crate) fn insert_or_held(&mut self, entry: RouteEntry) -> Result<(), RouteEntry> {
        let mut node = self.tries.entry(entry.method).or_default();
        let (walk, ends_in_rest) = match entry.pattern.segments.split_last() {
            Some((Segment::Rest(_), init)) => (init, true),
            _ => (entry.pattern.segments.as_slice(), false),
        };
        for segment in walk {
            node = match segment {
                Segment::Literal(text) => node.literals.entry(text.clone()).or_default(),
                Segment::Param(_) | Segment::Rest(_) => &mut **node.param.get_or_insert_with(Box::default),
            };
        }
        let slot = if ends_in_rest { &mut node.rest } else { &mut node.leaf };
        if let Some(held) = slot {
            return Err(held.clone());
        }
        *slot = Some(entry);
        Ok(())
    }

    /// The route of `method` (`HEAD` reads `Get`) and `path` (the part after `/api/<package>`, raw, with its percent forms).
    /// Each segment is percent-decoded before it is compared or put in a parameter; a segment that does not decode to
    /// UTF-8, or a decoded `.` or `..`, or one with a decoded `/`, `\` or control character, or an empty one, gives
    /// `BadPath`. An empty path and `/` are the root. A trailing
    /// `/` of a path that is not the root is dropped before the match.
    #[must_use]
    pub fn find(&self, method: &str, path: &str) -> RouteLookup {
        // A generation with no routes has nothing at any path, whatever the path looks like.
        if self.tries.is_empty() {
            return RouteLookup::NotFound;
        }
        let Some(segments) = split_path(path) else {
            return RouteLookup::BadPath;
        };
        if let Some(wanted) = RouteMethod::of_request(method)
            && let Some(entry) = self.lookup(wanted, &segments)
        {
            return RouteLookup::Found(RouteMatch {
                params: parameters(entry, &segments),
                entry: entry.clone(),
                generation: self.generation,
                hold: None,
            });
        }
        let mut allow = Vec::new();
        for held in [RouteMethod::Get, RouteMethod::Post, RouteMethod::Put, RouteMethod::Patch, RouteMethod::Delete] {
            if self.lookup(held, &segments).is_some() {
                allow.push(held.as_str());
                if held == RouteMethod::Get {
                    allow.push("HEAD");
                }
            }
        }
        if allow.is_empty() { RouteLookup::NotFound } else { RouteLookup::MethodNotAllowed { allow } }
    }

    /// True when the table has a `stream` route.
    #[must_use]
    pub fn has_stream(&self) -> bool {
        fn any_stream(node: &Node) -> bool {
            node.leaf.as_ref().is_some_and(|entry| entry.stream)
                || node.rest.as_ref().is_some_and(|entry| entry.stream)
                || node.literals.values().any(any_stream)
                || node.param.as_deref().is_some_and(any_stream)
        }
        self.tries.values().any(any_stream)
    }

    /// Names the generation that owns this table: the pool does it when it makes a generation.
    pub(crate) fn set_generation(&mut self, number: u64) {
        self.generation = number;
    }

    fn lookup(&self, method: RouteMethod, segments: &[String]) -> Option<&RouteEntry> {
        walk(self.tries.get(&method)?, segments)
    }
}

/// The route below `node` for `segments`: a literal first, then a parameter, then a rest (one segment or more).
fn walk<'a>(node: &'a Node, segments: &[String]) -> Option<&'a RouteEntry> {
    let Some((segment, after)) = segments.split_first() else {
        return node.leaf.as_ref();
    };
    node.literals
        .get(segment)
        .and_then(|next| walk(next, after))
        .or_else(|| node.param.as_deref().and_then(|next| walk(next, after)))
        .or(node.rest.as_ref())
}

fn parameters(entry: &RouteEntry, segments: &[String]) -> BTreeMap<String, String> {
    let mut params = BTreeMap::new();
    for (at, segment) in entry.pattern.segments.iter().enumerate() {
        match (segment, segments.get(at..)) {
            (Segment::Param(name), Some([value, ..])) => {
                params.insert(name.clone(), value.clone());
            }
            (Segment::Rest(name), Some(rest)) => {
                params.insert(name.clone(), rest.join("/"));
            }
            _ => {}
        }
    }
    params
}

/// The decoded segments of a request path, or `None` for a path that is `BadPath`.
fn split_path(path: &str) -> Option<Vec<String>> {
    if path.is_empty() || path == "/" {
        return Some(Vec::new());
    }
    let path = path.strip_prefix('/')?;
    let path = path.strip_suffix('/').unwrap_or(path);
    path.split('/').map(decode).collect()
}

/// One segment with its percent forms decoded. `None` for an empty segment, a `%` with no two hex digits after it, a
/// result that is not UTF-8, a result that is `.` or `..`, and a result with `/`, `\` or a control character (such a
/// segment is not a name).
fn decode(part: &str) -> Option<String> {
    if part.is_empty() {
        return None;
    }
    let bytes = part.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        if byte == b'%' {
            let high = hex(*bytes.get(at + 1)?)?;
            let low = hex(*bytes.get(at + 2)?)?;
            out.push(high << 4 | low);
            at += 3;
        } else {
            out.push(byte);
            at += 1;
        }
    }
    let text = String::from_utf8(out).ok()?;
    // A name with a separator or a control character, once decoded, is how `..` gets into a parameter that a function
    // maps to a key or a file; `a%2Fb` and `a/b` would also give one value.
    let is_name = text != "." && text != ".." && !text.chars().any(|c| c == '/' || c == '\\' || c.is_control());
    is_name.then_some(text)
}

fn hex(digit: u8) -> Option<u8> {
    match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        b'a'..=b'f' => Some(digit - b'a' + 10),
        b'A'..=b'F' => Some(digit - b'A' + 10),
        _ => None,
    }
}
