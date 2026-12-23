//! The grants of a package (spec 16.3, rulings 2 to 5 of plan 4f).
//!
//! `Grants` is the stored form of `_packages.grants` and also the asked form of a manifest. The functions here only
//! decide; the callers do the refusals.
use std::collections::BTreeMap;

use crate::names::PackageName;

/// One capability of spec 16.3.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Capability {
    /// Requests to hosts.
    Fetch,
    /// Raw SQL with full authority.
    Sql,
    /// Listeners.
    Listen,
    /// Sessions that a route of the package starts (the package-sessions design).
    Sessions,
}

impl Capability {
    /// Each capability, in the order of the plan lines: fetch, sql, listen, sessions.
    pub const ALL: [Capability; 4] = [Capability::Fetch, Capability::Sql, Capability::Listen, Capability::Sessions];

    /// `fetch`, `sql`, `listen` or `sessions`.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Capability::Fetch => "fetch",
            Capability::Sql => "sql",
            Capability::Listen => "listen",
            Capability::Sessions => "sessions",
        }
    }

    /// The capability of a name; `None` for another text.
    #[must_use]
    pub fn parse(text: &str) -> Option<Capability> {
        Capability::ALL.into_iter().find(|capability| capability.name() == text)
    }
}

/// What a package may use (spec 16.3): the stored form of `_packages.grants` (ruling 2), also the asked form of a
/// manifest. `{}` is no grant.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Grants {
    /// Host patterns: `api.example.com`, `*.example.com` or `*`.
    #[serde(default)]
    pub fetch: Vec<String>,
    /// Raw SQL with full authority.
    #[serde(default)]
    pub sql: bool,
    /// Listener names.
    #[serde(default)]
    pub listen: Vec<String>,
    /// The sessions that a route of the package may start; `None` for no such grant.
    #[serde(default)]
    pub sessions: Option<SessionsGrant>,
}

/// The capability `sessions`: the roles that a session of the package may have, the role of a user that the package may
/// make, and the demo start.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionsGrant {
    /// The roles that a started session may have.
    pub start: Vec<String>,
    /// The role of a user that a start may make; one of `start`.
    #[serde(default)]
    pub create: Option<String>,
    /// The demo start; `None` for no demo start.
    #[serde(default)]
    pub demo: Option<DemoGrant>,
}

/// The demo start of the capability `sessions`.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DemoGrant {
    /// The most demo starts in one hour; `None` for the default.
    #[serde(default)]
    pub max_starts_per_hour: Option<u32>,
}

impl SessionsGrant {
    /// The first role bound that this grant breaks, as a text: a role of `start` that is not in `auth.roles`, that is a
    /// manager role, or that is `auth.firstRole`; then a `create` that is not in `start`. `None` when each bound holds.
    #[must_use]
    pub fn role_problem(&self, roles: &[String], manager_roles: &[String], first_role: &str) -> Option<String> {
        for role in &self.start {
            if !roles.contains(role) {
                return Some(format!(
                    "the role {role} of sessions.start is not in auth.roles: add it to auth.roles, or change sessions.start in the manifest"
                ));
            }
            if manager_roles.contains(role) {
                return Some(format!(
                    "the role {role} of sessions.start is a manager role: take it out of auth.managerRoles, or change sessions.start in the manifest"
                ));
            }
            if role == first_role {
                return Some(format!(
                    "the role {role} of sessions.start is the role of the first user: set auth.firstRole to another role of auth.roles, or change sessions.start in the manifest"
                ));
            }
        }
        match &self.create {
            Some(create) if !self.start.contains(create) => {
                Some(format!("the role {create} of sessions.create is not in sessions.start: change the manifest"))
            }
            _ => None,
        }
    }
}

/// A `grants` text that is not the stored form.
#[derive(Debug, thiserror::Error)]
#[error("the grants are not {{\"fetch\":[..],\"sql\":bool,\"listen\":[..],\"sessions\":null|{{..}}}}: {0}")]
pub struct GrantsError(String);

impl Grants {
    /// Reads the column text.
    ///
    /// # Errors
    /// `GrantsError` for another form.
    pub fn parse(text: &str) -> Result<Grants, GrantsError> {
        // Serde reads a struct from an array too, so the shape is checked first. The struct is read from the text, not from
        // a `Value`, because a `Value` keeps the last of two equal keys and the struct refuses the second one.
        if !text.trim_start().starts_with('{') {
            return Err(GrantsError("not an object".to_string()));
        }
        serde_json::from_str(text).map_err(|error| GrantsError(error.to_string()))
    }

    /// The column text: the four keys, in the order fetch, sql, listen, sessions.
    #[must_use]
    pub fn to_json(&self) -> String {
        serde_json::json!({"fetch": self.fetch, "sql": self.sql, "listen": self.listen, "sessions": self.sessions}).to_string()
    }

    /// The grant of the app's own code in a single bundle (ruling 9): `fetch: ["*"]`, `sql: true`, no listener.
    #[must_use]
    pub fn app_code() -> Grants {
        Grants { fetch: vec!["*".to_string()], sql: true, listen: Vec::new(), sessions: None }
    }

    /// True when the value of `capability` is not empty (a list with an entry, `sql: true`, or a sessions grant).
    #[must_use]
    pub fn asks(&self, capability: Capability) -> bool {
        match capability {
            Capability::Fetch => !self.fetch.is_empty(),
            Capability::Sql => self.sql,
            Capability::Listen => !self.listen.is_empty(),
            Capability::Sessions => self.sessions.is_some(),
        }
    }

    /// The value of `capability` as JSON: the list, the boolean, or the sessions object or `null` (the `asked` of a plan
    /// line).
    #[must_use]
    pub fn value_of(&self, capability: Capability) -> serde_json::Value {
        match capability {
            Capability::Fetch => serde_json::json!(self.fetch),
            Capability::Sql => serde_json::json!(self.sql),
            Capability::Listen => serde_json::json!(self.listen),
            Capability::Sessions => serde_json::json!(self.sessions),
        }
    }

    /// True when a fetch pattern matches the URL host `host` (ruling 5).
    #[must_use]
    pub fn allows_host(&self, host: &UrlHost) -> bool {
        self.fetch.iter().any(|pattern| host_matches(pattern, host))
    }

    /// True when `name` is a granted listener name.
    #[must_use]
    pub fn allows_listen(&self, name: &str) -> bool {
        self.listen.iter().any(|granted| granted == name)
    }

    /// The capabilities of `asked` that `self` does not cover (ruling 3), in the order of `Capability::ALL`. A stored
    /// sessions grant covers only the same ask: each of its parts widens what a package can start.
    #[must_use]
    pub fn covers(&self, asked: &Grants) -> Vec<Capability> {
        let covered_fetch = asked.fetch.iter().all(|pattern| self.fetch.iter().any(|granted| pattern_covers(granted, pattern)));
        let covered_listen = asked.listen.iter().all(|name| self.allows_listen(name));
        let covered_sessions = asked.sessions.is_none() || self.sessions == asked.sessions;
        let covered = [covered_fetch, !asked.sql || self.sql, covered_listen, covered_sessions];
        Capability::ALL.into_iter().zip(covered).filter(|(_, covered)| !covered).map(|(capability, _)| capability).collect()
    }

    /// The grant in force (ruling 4): what `asked` asks and `stored` covers.
    #[must_use]
    pub fn effective(stored: &Grants, asked: &Grants) -> Grants {
        Grants {
            fetch: asked
                .fetch
                .iter()
                .filter(|pattern| stored.fetch.iter().any(|granted| pattern_covers(granted, pattern)))
                .cloned()
                .collect(),
            sql: stored.sql && asked.sql,
            listen: asked.listen.iter().filter(|name| stored.allows_listen(name)).cloned().collect(),
            sessions: asked.sessions.clone().filter(|_| stored.sessions == asked.sessions),
        }
    }

    /// `self` with the value of `capability` taken from `from`.
    #[must_use]
    pub fn with_from(&self, from: &Grants, capability: Capability) -> Grants {
        let mut grants = self.clone();
        match capability {
            Capability::Fetch => grants.fetch.clone_from(&from.fetch),
            Capability::Sql => grants.sql = from.sql,
            Capability::Listen => grants.listen.clone_from(&from.listen),
            Capability::Sessions => grants.sessions.clone_from(&from.sessions),
        }
        grants
    }

    /// `self` with no value for `capability`.
    #[must_use]
    pub fn without(&self, capability: Capability) -> Grants {
        self.with_from(&Grants::default(), capability)
    }
}

/// A host in the form that `url` gives: lower case, one trailing `.` removed, IPv4 in dotted form, IPv6 in brackets. Only
/// the constructors make one, so `host_matches` cannot get raw text such as `0177.0.0.1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlHost(String);

impl UrlHost {
    /// The host of `url`; `None` for a URL with no host.
    #[must_use]
    pub fn of_url(url: &url::Url) -> Option<UrlHost> {
        let host = url.host_str()?;
        let host = host.strip_suffix('.').unwrap_or(host);
        if host.is_empty() { None } else { Some(UrlHost(host.to_string())) }
    }

    /// The host of the text `text` (a bare host: no scheme, port, path or user), read as `url` reads it.
    #[must_use]
    pub fn parse(text: &str) -> Option<UrlHost> {
        let url = url::Url::parse(&format!("http://{text}/")).ok()?;
        let bare = url.username().is_empty() && url.password().is_none() && url.port().is_none() && url.path() == "/";
        if bare && url.query().is_none() && url.fragment().is_none() { UrlHost::of_url(&url) } else { None }
    }

    /// The host text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// True when the pattern `pattern` matches the URL host `host` (ruling 5).
#[must_use]
pub fn host_matches(pattern: &str, host: &UrlHost) -> bool {
    let host = host.as_str();
    if pattern == "*" {
        return true;
    }
    if is_ip_literal(host) {
        return pattern == host;
    }
    match pattern.strip_prefix("*.") {
        None => pattern == host,
        Some(suffix) => is_below(host, suffix),
    }
}

/// True when the granted pattern `granted` covers the asked pattern `asked` (ruling 3).
#[must_use]
pub fn pattern_covers(granted: &str, asked: &str) -> bool {
    if granted == asked || granted == "*" {
        return true;
    }
    if asked == "*" {
        return false;
    }
    let Some(suffix) = granted.strip_prefix("*.") else { return false };
    let host = asked.strip_prefix("*.").unwrap_or(asked);
    !is_ip_literal(host) && is_below(host, suffix)
}

fn is_ip_literal(host: &str) -> bool {
    host.starts_with('[') || host.parse::<std::net::Ipv4Addr>().is_ok()
}

/// True when `host` is a name below `suffix`: it ends with `.suffix` and is longer.
fn is_below(host: &str, suffix: &str) -> bool {
    host.len() > suffix.len() + 1 && host.ends_with(suffix) && host.as_bytes().get(host.len() - suffix.len() - 1) == Some(&b'.')
}

/// `^[a-z][a-z0-9-]{0,31}$`: the one rule for a listener name: in a manifest, in the decl of a Rust package, and in the
/// short part of the name of `listeners.define` (part 3c-2). It is here so that each crate that checks a name uses it.
#[must_use]
pub fn is_listener_name(text: &str) -> bool {
    let mut bytes = text.bytes();
    text.len() <= 32 && matches!(bytes.next(), Some(b'a'..=b'z')) && bytes.all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
}

/// The grants of a set of packages; a package with no entry has no grant.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackageGrants {
    by_package: BTreeMap<PackageName, Grants>,
}

impl PackageGrants {
    /// The grants of `by_package`.
    #[must_use]
    pub fn new(by_package: BTreeMap<PackageName, Grants>) -> PackageGrants {
        PackageGrants { by_package }
    }

    /// The grant of `package`, or `None` for no grant.
    #[must_use]
    pub fn of(&self, package: &PackageName) -> Option<&Grants> {
        self.by_package.get(package)
    }

    /// True when `package` has the grant `sql`.
    #[must_use]
    pub fn allows_sql(&self, package: &PackageName) -> bool {
        self.of(package).is_some_and(|grants| grants.sql)
    }

    /// `Grants::app_code()` for each of `packages` (ruling 9).
    #[must_use]
    pub fn app_code(packages: impl IntoIterator<Item = PackageName>) -> PackageGrants {
        PackageGrants { by_package: packages.into_iter().map(|package| (package, Grants::app_code())).collect() }
    }

    /// Sets the grant of one package.
    pub fn set(&mut self, package: PackageName, grants: Grants) {
        self.by_package.insert(package, grants);
    }

    /// The first of `names` that `package` has no grant for (ruling 8; 3c-2 calls it at load).
    ///
    /// # Errors
    /// The first name with no grant.
    pub fn check_listeners(&self, package: &PackageName, names: &[String]) -> Result<(), String> {
        let granted = self.of(package);
        match names.iter().find(|name| !granted.is_some_and(|grants| grants.allows_listen(name))) {
            Some(name) => Err(name.clone()),
            None => Ok(()),
        }
    }
}
