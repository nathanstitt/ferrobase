//! The declaration of a Rust package (spec 12.2, rulings 3 and 5 of plan 4b) and its check.

use std::collections::{BTreeMap, BTreeSet};

pub use ferrobase_data::AuditReaders;
use ferrobase_data::{AUDIT_REGISTRATION, AuditRegistration, AuditSet, PackageName, Peers, Schema};
use ferrobase_js::Catalogue;

use crate::manifest::{
    ClientParts, CompiledManifest, ConfigKey, ConfigType, Ctx, HelpTokenSource, MANIFEST_FORMAT, ManifestCsp, ManifestError, Nav,
    PackageKind, SecretKey, ServerStarts, SettingsScreen, capabilities_of, check_client, check_description, check_name,
    check_native_modules, check_settings, clip, is_listener_name, is_native_module, is_plain_relative,
};
use crate::version::{PackageVersion, VersionRange};

/// The most entries of a list of a decl, as in a JS manifest.
const MAX_ENTRIES: usize = 256;
/// The most segments of a top-level path.
const MAX_PATH_SEGMENTS: usize = 8;
/// The most bytes of a top-level path.
const MAX_PATH_BYTES: usize = 64;
/// The most audit decls of a Rust package.
const MAX_AUDIT_DECLS: usize = 64;
/// The first line of each migration file (fact C12).
const MIGRATION_HEADER: &str = "-- ferrobase migration, format 1";

/// One setting or secret of a Rust package (spec 12.2). The full key is `pkg.<package>.<key>`.
#[derive(Debug, Clone, Copy)]
pub struct KeyDecl {
    /// The short key: 1 to 3 parts of `[a-z][a-zA-Z0-9]*` joined by `.`, at most 48 bytes (`relay.host`). The registry of
    /// the settings refuses a key below another key (`relay` with `relay.host`).
    pub key: &'static str,
    /// The type (a secret is a text; its `key_type` is `ConfigType::String`).
    pub key_type: ConfigType,
    /// The default as JSON text (`"30"`, `"\"hello\""`, `"\"5m\""`), or `None`. A secret has none.
    pub default: Option<&'static str>,
    /// One line, 1 to 200 characters.
    pub description: &'static str,
}

/// How a listener of a Rust package uses TLS (mail-1a, ruling 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListenerTls {
    /// No TLS mode: the listener takes the `/plain` form only.
    None,
    /// Each connection starts with a TLS handshake.
    Implicit,
    /// A connection starts plain and the package can start TLS on it.
    StartTls,
}

/// One listener name of a Rust package (spec 12.6). The full name is `<package>.<name>`.
#[derive(Debug, Clone, Copy)]
pub struct ListenerDecl {
    /// `^[a-z][a-z0-9-]{0,31}$`.
    pub name: &'static str,
    /// The port that the package asks for. The bind of the operator decides (ruling 19).
    pub port: u16,
    /// The TLS mode of the listener.
    pub tls: ListenerTls,
}

/// One migration file, embedded with `include_str!`.
#[derive(Debug, Clone, Copy)]
pub struct EmbeddedMigration {
    /// `NNNN_<word>.sql`.
    pub name: &'static str,
    /// The text of the file.
    pub sql: &'static str,
}

/// The declaration of a Rust package (spec 12.2, rulings 3 and 5 of plan 4b).
#[derive(Debug, Clone, Copy)]
pub struct PackageDecl {
    /// The package name.
    pub name: &'static str,
    /// The crate version (`env!("CARGO_PKG_VERSION")`).
    pub version: &'static str,
    /// The crate name (`env!("CARGO_PKG_NAME")`): `source` is `{"builtin": "<crate_name>"}`.
    pub crate_name: &'static str,
    /// One line, 1 to 200 characters.
    pub description: &'static str,
    /// Ranges by name, only of Rust packages. No `ferrobase` key.
    pub peer_versions: &'static [(&'static str, &'static str)],
    /// The compiled schema JSON (`include_str!`), or `None`.
    pub schema: Option<&'static str>,
    /// The migrations, in order.
    pub migrations: &'static [EmbeddedMigration],
    /// Each `_<name>_<table>`.
    pub private_tables: &'static [&'static str],
    /// Each `<name>.<...>`.
    pub registries: &'static [ferrobase_js::RegistryDecl],
    /// The settings.
    pub config: &'static [KeyDecl],
    /// The secrets.
    pub secrets: &'static [KeyDecl],
    /// Short keys of `config` or `secrets` that make the package active.
    pub required: &'static [&'static str],
    /// The listener names; `compile_rust` copies them to `capabilities.listen`.
    pub listeners: &'static [ListenerDecl],
    /// Such as `/.well-known/caldav` (ruling 13). A request goes to the package when its path is one of these paths or is
    /// below one, except for a path of `exact_paths`.
    pub top_level_paths: &'static [&'static str],
    /// The paths of `top_level_paths` that take only themselves, such as `/mail/config-v1.1.xml` (ruling 62 of plan
    /// mail-2): a path below one goes to the app.
    pub exact_paths: &'static [&'static str],
    /// For the operator's view (spec 16.4); no grant.
    pub capabilities: CapabilitiesDecl,
    /// True when `RustPackage::seed` gives a seed (plan 4d, ruling 24). The decl says it because the binary reads it before
    /// it makes a context: a package that says `true` and gives no seed fails the run with `seed_missing`.
    pub has_seed: bool,
    /// The client parts (ruling 3 of plan 4e): routes, navigation, settings screens and help in a companion npm package.
    /// `None` for a package with no client part.
    pub client: Option<ClientDecl>,
    /// The private tables that hold values sealed with a package key (ruling 4 of plan mail-1b): a master key rotation
    /// seals them again, `secrets.reset` removes them, and a start with no key file stops when one is there.
    pub wrapped_tables: &'static [WrappedTable],
    /// The collections of this package whose changes the core audit log records (design of the audit log, section 3.1).
    pub audit: &'static [AuditDecl],
}

/// One collection of a Rust package that the audit log records: each commit that changes one of its records writes one
/// row of the core collection `audit`, with the old and the new value of each field of `fields` that changed.
#[derive(Debug, Clone, Copy)]
pub struct AuditDecl {
    /// The short name of a collection of this package.
    pub collection: &'static str,
    /// The fields to record. With `redact`, at least 1, at most 64.
    pub fields: &'static [&'static str],
    /// The fields whose change is recorded with no value: the old and the new value of each one is the marker
    /// `{"_redacted": true}`. A redacted field may have a field read rule. `&[]`: none.
    pub redact: &'static [&'static str],
    /// A required relation field of the collection. After the record is deleted, its audit rows are readable by each
    /// user who can read the row that this field names. `None`: only a superuser and, with `Managers`, each manager read
    /// them.
    pub parent: Option<&'static str>,
    /// Who reads the rows besides a superuser: `Rule` (the readers of the record, or of the parent after a delete), or
    /// `Managers` (also each manager, for each row of the collection).
    pub readers: AuditReaders,
}

/// One private table of a Rust package that holds values sealed with a package key (ruling 4 of plan mail-1b). The
/// three statements are static texts of the decl: no statement text is built from a value. Each runs under an
/// authorizer layer that lets it read and write `table` only.
#[derive(Debug, Clone, Copy)]
pub struct WrappedTable {
    /// A private table of the package.
    pub table: &'static str,
    /// The package label of the seal (ruling 3): `^[a-z][a-z0-9-]{0,31}$`.
    pub label: &'static str,
    /// Gives `(key, aad, value)` for each sealed value.
    pub select: &'static str,
    /// Sets `?1` (the new value) where the key is `?2`.
    pub update: &'static str,
    /// Removes the sealed values (`secrets.reset`).
    pub reset: &'static str,
}

/// The statements of the wrapped tables of `decl`, for the auth service (`AuthParts::package_wrapped`). Call it on a decl
/// that [`compile_rust`] accepted.
#[must_use]
pub fn wrapped_of(decl: &PackageDecl) -> Vec<ferrobase_auth::secrets::PackageWrapped> {
    decl.wrapped_tables
        .iter()
        .map(|wrapped| ferrobase_auth::secrets::PackageWrapped {
            package: decl.name.to_string(),
            table: wrapped.table,
            label: wrapped.label,
            select: wrapped.select,
            update: wrapped.update,
            reset: wrapped.reset,
        })
        .collect()
}

/// One navigation entry of a Rust package.
#[derive(Debug, Clone, Copy)]
pub struct NavDecl {
    /// The text of the entry, 1 to 64 characters.
    pub label: &'static str,
    /// The icon name, 1 to 64 bytes of `[a-z0-9-]`.
    pub icon: &'static str,
    /// The place in the navigation.
    pub order: i64,
}

/// One settings screen of a Rust package; `component` is a module path in the companion.
#[derive(Debug, Clone, Copy)]
pub struct SettingsDecl {
    /// The id, `^[a-z][a-z0-9-]{0,31}$`, unique in the package.
    pub id: &'static str,
    /// The text of the screen, 1 to 64 characters.
    pub label: &'static str,
    /// The module path, relative to the companion's root.
    pub component: &'static str,
}

/// The client parts of a Rust package (ruling 3 of plan 4e): its files are in the companion npm package `npm`.
#[derive(Debug, Clone, Copy)]
pub struct ClientDecl {
    /// The npm name of the companion (`@ferrobase/fbclient-client`).
    pub npm: &'static str,
    /// The routes directory, relative to the companion's root.
    pub routes: Option<&'static str>,
    /// The public routes directory (`client.publicRoutes`), relative to the companion's root.
    pub public_routes: Option<&'static str>,
    /// The help directory, relative to the companion's root.
    pub help: Option<&'static str>,
    /// The navigation entry.
    pub nav: Option<NavDecl>,
    /// The settings screens, in order.
    pub settings: &'static [SettingsDecl],
    /// The native modules of the client.
    pub native_modules: &'static [&'static str],
    /// The help tokens (ruling 30): each names a `string` key of the decl's `config`.
    pub help_tokens: &'static [HelpTokenDecl],
}

/// One help token of a Rust package.
#[derive(Debug, Clone, Copy)]
pub struct HelpTokenDecl {
    /// The token name, `^[a-z][a-z0-9-]{0,31}$`, not `server-host`.
    pub name: &'static str,
    /// The short key of a `string` setting of the decl's `config`.
    pub setting: &'static str,
}

/// The capabilities of a Rust package, as `&'static` data. Its listener names are the `listeners` of the decl.
#[derive(Debug, Clone, Copy, Default)]
pub struct CapabilitiesDecl {
    /// Host patterns, as in a JS manifest.
    pub fetch: &'static [&'static str],
    /// Raw SQL with full authority.
    pub sql: bool,
}

/// Checks `decl` (ruling 5) and gives its compiled manifest (ruling 4).
///
/// # Errors
/// The first `ManifestError`, with `file` `rust:<crate_name>`.
pub fn compile_rust(decl: &PackageDecl) -> Result<CompiledManifest, ManifestError> {
    let ctx = Ctx { directory: decl.name, file: format!("rust:{}", decl.crate_name) };
    check_name(&ctx, decl.name)?;
    let version = PackageVersion::parse(decl.version).map_err(|error| ctx.err(error.code(), "version", error.to_string()))?;
    check_description(&ctx, "description", decl.description)?;
    let peer_versions = check_rust_peers(&ctx, decl)?;
    let (config, secrets) = settings_of(&ctx, decl)?;
    check_settings(&ctx, &config, &secrets)?;
    check_required(&ctx, decl, &config)?;
    check_private_tables(&ctx, decl)?;
    check_wrapped_tables(&ctx, decl)?;
    check_registries(&ctx, decl)?;
    check_listeners(&ctx, decl)?;
    check_paths(&ctx, decl)?;
    let schema = check_schema(&ctx, decl, &peer_versions)?;
    check_audit(&ctx, decl, schema.as_ref())?;
    check_migrations(&ctx, decl)?;
    let fetch = decl.capabilities.fetch.iter().map(|host| (*host).to_string()).collect();
    let listen = decl.listeners.iter().map(|listener| listener.name.to_string()).collect();
    let capabilities = capabilities_of(&ctx, fetch, decl.capabilities.sql, listen)?;
    let (client, native_modules) = client_of(&ctx, decl, &config)?;

    Ok(CompiledManifest {
        format_version: MANIFEST_FORMAT,
        kind: PackageKind::Rust,
        name: decl.name.to_string(),
        version: version.as_str().to_string(),
        description: decl.description.to_string(),
        peer_versions,
        optional_peers: Vec::new(),
        peer_sources: BTreeMap::new(),
        schema: None,
        migrations: None,
        server: None,
        seed: None,
        config,
        secrets,
        capabilities,
        // A Rust package adds no origin to the policy of the app HTML (ruling 11).
        csp: ManifestCsp::default(),
        client,
        native_modules,
        // A Rust package has no JS route calls.
        route_memory_mb: None,
    })
}

/// The client parts and the native modules of `decl`, checked with the rules of a JS manifest (rulings 3, 30 and 31 of
/// plan 4e). The npm name of the companion stays in the decl: the stored form has no Rust-only fact.
fn client_of(ctx: &Ctx, decl: &PackageDecl, config: &BTreeMap<String, ConfigKey>) -> Checked<(ClientParts, Vec<String>)> {
    let Some(client) = decl.client else { return Ok((ClientParts::default(), Vec::new())) };
    let fail = |field: &str, message: String| ctx.err("manifest_client", field, message);
    if !is_native_module(client.npm) {
        return Err(fail("client.npm", format!("\"{}\" is not the name of an npm package (at most 214 bytes)", clip(client.npm))));
    }
    // A JS manifest's paths are checked against its directory; a companion is not on this machine at compile time, so
    // the form is checked here and the directory at each client build (`rust_client_path`).
    for (field, path) in [("client.routes", client.routes), ("client.publicRoutes", client.public_routes), ("client.help", client.help)] {
        if path.is_some_and(|path| !is_plain_relative(path)) {
            return Err(fail(field, "the path is not a relative path of normal parts with / (at most 255 bytes)".to_string()));
        }
    }
    if client.help_tokens.len() > MAX_ENTRIES {
        return Err(fail("client.helpTokens", format!("more than {MAX_ENTRIES} tokens")));
    }
    let mut help_tokens = BTreeMap::new();
    for token in client.help_tokens {
        let source = HelpTokenSource { setting: token.setting.to_string() };
        if help_tokens.insert(token.name.to_string(), source).is_some() {
            return Err(fail(&format!("client.helpTokens.{}", clip(token.name)), "the token is given two times".to_string()));
        }
    }
    let parts = ClientParts {
        routes: client.routes.map(str::to_string),
        nav: client.nav.map(|nav| Nav { label: nav.label.to_string(), icon: nav.icon.to_string(), order: nav.order }),
        settings: client
            .settings
            .iter()
            .map(|screen| SettingsScreen {
                id: screen.id.to_string(),
                label: screen.label.to_string(),
                component: screen.component.to_string(),
            })
            .collect(),
        help: client.help.map(str::to_string),
        help_tokens,
        slot_types: BTreeMap::new(),
        slots: BTreeMap::new(),
        public_routes: client.public_routes.map(str::to_string),
        // The whole companion is client code (ruling 15 of plan wrong-side-imports): a decl names no folder.
        only: Vec::new(),
    };
    check_client(ctx, &parts, config, &ServerStarts::default())?;
    let native_modules = check_native_modules(ctx, client.native_modules.iter().map(|module| (*module).to_string()).collect())?;
    Ok((parts, native_modules))
}

/// `pkg.<package>.<key>`.
#[must_use]
pub fn full_key(package: &str, key: &str) -> String {
    format!("pkg.{package}.{key}")
}

/// Parses a duration text (ruling 14) to milliseconds; `None` for a text of another form or above `i64::MAX` ms.
#[must_use]
pub fn duration_ms(text: &str) -> Option<i64> {
    let (digits, unit_ms) = if let Some(digits) = text.strip_suffix("ms") {
        (digits, 1_i64)
    } else if let Some(digits) = text.strip_suffix('s') {
        (digits, 1_000)
    } else if let Some(digits) = text.strip_suffix('m') {
        (digits, 60_000)
    } else if let Some(digits) = text.strip_suffix('h') {
        (digits, 3_600_000)
    } else {
        (text.strip_suffix('d')?, 86_400_000)
    };
    if !(1..=12).contains(&digits.len()) || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<i64>().ok()?.checked_mul(unit_ms)
}

type Checked<T> = Result<T, ManifestError>;

fn check_rust_peers(ctx: &Ctx, decl: &PackageDecl) -> Checked<BTreeMap<String, String>> {
    let fail = |field: &str, message: String| ctx.err("manifest_peers", field, message);
    if decl.peer_versions.len() > MAX_ENTRIES {
        return Err(fail("peerVersions", format!("peerVersions has more than {MAX_ENTRIES} entries")));
    }
    let mut peers = BTreeMap::new();
    for (name, range) in decl.peer_versions {
        if *name == "ferrobase" {
            return Err(fail("peerVersions", "a Rust package has no key ferrobase: the binary is its own version".to_string()));
        }
        PackageName::parse(name).map_err(|error| fail("peerVersions", format!("a peer name is not valid: {error}")))?;
        if *name == decl.name {
            return Err(fail("peerVersions", "a package cannot be its own peer".to_string()));
        }
        VersionRange::parse(range).map_err(|error| ctx.err(error.code(), &format!("peerVersions.{name}"), error.to_string()))?;
        if peers.insert((*name).to_string(), (*range).to_string()).is_some() {
            return Err(fail("peerVersions", format!("the peer \"{}\" is given two times", clip(name))));
        }
    }
    Ok(peers)
}

/// The maps that `check_settings` reads. A key given two times, a secret that is not a text and a secret with a default
/// are errors here: a map would drop or hide them.
fn settings_of(ctx: &Ctx, decl: &PackageDecl) -> Checked<(BTreeMap<String, ConfigKey>, BTreeMap<String, SecretKey>)> {
    let fail = |field: String, message: &str| ctx.err("manifest_key", &field, message);
    let mut config = BTreeMap::new();
    for key in decl.config {
        let field = format!("config.{}", clip(key.key));
        let default = match key.default {
            Some(text) => Some(
                ferrobase_json::from_str::<serde_json::Value>(text)
                    .map_err(|_| fail(format!("{field}.default"), "the default is not JSON text"))?,
            ),
            None => None,
        };
        let setting = ConfigKey { key_type: key.key_type, default, description: key.description.to_string() };
        if config.insert(key.key.to_string(), setting).is_some() {
            return Err(fail(field, "a key is given two times"));
        }
    }
    let mut secrets = BTreeMap::new();
    for key in decl.secrets {
        let field = format!("secrets.{}", clip(key.key));
        if key.key_type != ConfigType::String {
            return Err(fail(field, "a secret is a text: give ConfigType::String"));
        }
        if key.default.is_some() {
            return Err(fail(field, "a secret has no default"));
        }
        if secrets.insert(key.key.to_string(), SecretKey { description: key.description.to_string() }).is_some() {
            return Err(fail(field, "a key is given two times"));
        }
    }
    Ok((config, secrets))
}

fn check_required(ctx: &Ctx, decl: &PackageDecl, config: &BTreeMap<String, ConfigKey>) -> Checked<()> {
    let fail = |message: String| ctx.err("manifest_required", "required", message);
    let mut seen = BTreeSet::new();
    for key in decl.required {
        let is_secret = decl.secrets.iter().any(|secret| secret.key == *key);
        match config.get(*key) {
            None if !is_secret => return Err(fail(format!("\"{}\" is not a key of config or secrets", clip(key)))),
            Some(setting) if setting.default.is_some() => {
                return Err(fail(format!("\"{}\" has a default, so it always has a value: it cannot be required", clip(key))));
            }
            _ => {}
        }
        if !seen.insert(*key) {
            return Err(fail(format!("\"{}\" is given two times", clip(key))));
        }
    }
    Ok(())
}

/// `^_<name>_[a-z0-9][a-z0-9_]{0,62}$`
fn is_private_table(name: &str, text: &str) -> bool {
    let Some(rest) = text.strip_prefix('_').and_then(|rest| rest.strip_prefix(name)).and_then(|rest| rest.strip_prefix('_')) else {
        return false;
    };
    let mut bytes = rest.bytes();
    rest.len() <= 63
        && matches!(bytes.next(), Some(b'a'..=b'z' | b'0'..=b'9'))
        && bytes.all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_'))
}

fn check_private_tables(ctx: &Ctx, decl: &PackageDecl) -> Checked<()> {
    let fail = |message: String| ctx.err("manifest_private_table", "privateTables", message);
    if decl.private_tables.len() > MAX_ENTRIES {
        return Err(fail(format!("more than {MAX_ENTRIES} private tables")));
    }
    let mut seen = BTreeSet::new();
    for table in decl.private_tables {
        if !is_private_table(decl.name, table) {
            return Err(fail(format!("\"{}\" must match ^_{}_[a-z0-9][a-z0-9_]{{0,62}}$", clip(table), decl.name)));
        }
        if !seen.insert(*table) {
            return Err(fail(format!("\"{}\" is given two times", clip(table))));
        }
    }
    Ok(())
}

/// The names of a statement text, lower case: each run of `[A-Za-z0-9_]`. A table that a text names is one of them.
fn names_of(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).filter(|name| !name.is_empty()).map(str::to_ascii_lowercase).collect()
}

/// True when the first word of `text` is one of `words` (case is ignored).
fn starts_with_word(text: &str, words: &[&str]) -> bool {
    let first = text.trim_start().split(|c: char| !c.is_ascii_alphabetic()).next().unwrap_or_default();
    words.iter().any(|word| first.eq_ignore_ascii_case(word))
}

/// Ruling 4 of plan mail-1b: a wrapped table is a private table of the decl, its label has the form of a package label,
/// each statement names the table and no other private table of the decl, and `select` starts with `SELECT`, `update`
/// with `UPDATE` and `reset` with `DELETE` or `UPDATE`. At run, the layer of each statement holds it to its table.
fn check_wrapped_tables(ctx: &Ctx, decl: &PackageDecl) -> Checked<()> {
    let fail = |message: String| ctx.err("manifest_wrapped", "wrappedTables", message);
    if decl.wrapped_tables.len() > MAX_ENTRIES {
        return Err(fail(format!("more than {MAX_ENTRIES} wrapped tables")));
    }
    let mut seen = BTreeSet::new();
    for wrapped in decl.wrapped_tables {
        let table = wrapped.table;
        if !decl.private_tables.contains(&table) {
            return Err(fail(format!("\"{}\" is not a private table of the package", clip(table))));
        }
        // One entry for each table: a second entry would seal the values of the first one again with its own label.
        if !seen.insert(table) {
            return Err(fail(format!("\"{table}\" is given two times")));
        }
        if !ferrobase_auth::secrets::is_package_label(wrapped.label) {
            return Err(fail(format!("the label of \"{table}\" must match ^[a-z][a-z0-9-]{{0,31}}$")));
        }
        let statements = [
            ("select", wrapped.select, &["SELECT"][..]),
            ("update", wrapped.update, &["UPDATE"][..]),
            ("reset", wrapped.reset, &["DELETE", "UPDATE"][..]),
        ];
        for (field, text, words) in statements {
            if !starts_with_word(text, words) {
                return Err(fail(format!("the {field} statement of \"{table}\" must start with {}", words.join(" or "))));
            }
            let names = names_of(text);
            if !names.contains(&table.to_ascii_lowercase()) {
                return Err(fail(format!("the {field} statement of \"{table}\" does not name its table")));
            }
            if let Some(other) = decl.private_tables.iter().find(|other| **other != table && names.contains(&other.to_ascii_lowercase())) {
                return Err(fail(format!("the {field} statement of \"{table}\" names the table \"{other}\"")));
            }
        }
    }
    Ok(())
}

fn check_registries(ctx: &Ctx, decl: &PackageDecl) -> Checked<()> {
    let fail = |message: String| ctx.err("manifest_registry", "registries", message);
    if decl.registries.len() > MAX_ENTRIES {
        return Err(fail(format!("more than {MAX_ENTRIES} registries")));
    }
    for registry in decl.registries {
        let owned = registry.name.strip_prefix(decl.name).is_some_and(|rest| rest.starts_with('.'));
        if !owned {
            return Err(fail(format!("the registry \"{}\" does not start with \"{}.\"", clip(registry.name), decl.name)));
        }
    }
    Catalogue::new(decl.registries).map(|_| ()).map_err(|error| fail(error.to_string()))
}

fn check_listeners(ctx: &Ctx, decl: &PackageDecl) -> Checked<()> {
    let fail = |message: String| ctx.err("manifest_listener", "listeners", message);
    if decl.listeners.len() > MAX_ENTRIES {
        return Err(fail(format!("more than {MAX_ENTRIES} listeners")));
    }
    let mut seen = BTreeSet::new();
    for listener in decl.listeners {
        if !is_listener_name(listener.name) {
            return Err(fail(format!("\"{}\" must match ^[a-z][a-z0-9-]{{0,31}}$", clip(listener.name))));
        }
        if listener.port == 0 {
            return Err(fail(format!("the port of \"{}\" is 1 to 65535", listener.name)));
        }
        if !seen.insert(listener.name) {
            return Err(fail(format!("\"{}\" is given two times", listener.name)));
        }
    }
    Ok(())
}

/// Ruling 13 (and ruling 38 of plan mail-2): `/` and 1 to 8 segments of `[A-Za-z0-9._-]`, none of them `.` or `..`, at most
/// 64 bytes, no `/` at the end. The match of a request is exact, so a path that differs only in case is another path. The
/// binary checks a claimed path (a shared path) with the same rule.
#[must_use]
pub fn is_top_level_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix('/') else { return false };
    let segments: Vec<&str> = rest.split('/').collect();
    path.len() <= MAX_PATH_BYTES
        && segments.len() <= MAX_PATH_SEGMENTS
        && segments.iter().all(|segment| {
            !matches!(*segment, "" | "." | "..") && segment.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        })
}

fn check_paths(ctx: &Ctx, decl: &PackageDecl) -> Checked<()> {
    let fail = |message: String| ctx.err("manifest_path", "topLevelPaths", message);
    if decl.top_level_paths.len() > MAX_ENTRIES {
        return Err(fail(format!("more than {MAX_ENTRIES} paths")));
    }
    let mut seen = BTreeSet::new();
    for path in decl.top_level_paths {
        if !is_top_level_path(path) {
            return Err(fail(format!(
                "\"{}\" is not a path of 1 to {MAX_PATH_SEGMENTS} segments of A-Z, a-z, 0-9, ., _ and - (at most {MAX_PATH_BYTES} bytes, no / at the end)",
                clip(path)
            )));
        }
        if !seen.insert(*path) {
            return Err(fail(format!("\"{}\" is given two times", clip(path))));
        }
    }
    let mut exact = BTreeSet::new();
    for path in decl.exact_paths {
        if !seen.contains(path) {
            return Err(ctx.err("manifest_path", "exactPaths", format!("\"{}\" is not in topLevelPaths", clip(path))));
        }
        if !exact.insert(*path) {
            return Err(ctx.err("manifest_path", "exactPaths", format!("\"{}\" is given two times", clip(path))));
        }
    }
    Ok(())
}

/// The schema of the package alone, or `None` when it has none.
fn check_schema(ctx: &Ctx, decl: &PackageDecl, peer_versions: &BTreeMap<String, String>) -> Checked<Option<Schema>> {
    let Some(json) = decl.schema else { return Ok(None) };
    let fail = |message: String| ctx.err("manifest_schema", "schema", message);
    let name = PackageName::parse(decl.name).map_err(|error| fail(error.to_string()))?;
    let mut required = BTreeSet::new();
    for peer in peer_versions.keys() {
        required.insert(PackageName::parse(peer).map_err(|error| fail(error.to_string()))?);
    }
    Schema::from_compiled_with_peers(&name, json, &Peers { required, optional: BTreeSet::new() })
        .map(Some)
        .map_err(|error| fail(error.to_string()))
}

/// The registrations of the audit log of `decl`, in order, as the package `package`.
#[must_use]
pub fn audit_registrations(package: &PackageName, decl: &PackageDecl) -> Vec<AuditRegistration> {
    decl.audit
        .iter()
        .map(|audit| AuditRegistration {
            package: package.clone(),
            collection: audit.collection.to_string(),
            fields: audit.fields.iter().map(|field| (*field).to_string()).collect(),
            redact: audit.redact.iter().map(|field| (*field).to_string()).collect(),
            parent: audit.parent.map(str::to_string),
            readers: audit.readers,
        })
        .collect()
}

/// The checks of the audit decls of `decl` against `schema`, the schema of the package alone (design of the audit log,
/// section 3.3): `audit_registration` with the reason. The read rule of a built-in target of a parent is not in it, so
/// the start checks the decls again with the merged schema.
fn check_audit(ctx: &Ctx, decl: &PackageDecl, schema: Option<&Schema>) -> Checked<()> {
    let fail = |message: String| ctx.err(AUDIT_REGISTRATION, "audit", message);
    if decl.audit.is_empty() {
        return Ok(());
    }
    if decl.audit.len() > MAX_AUDIT_DECLS {
        return Err(fail(format!("the package has {} audit decls; it has at most {MAX_AUDIT_DECLS}", decl.audit.len())));
    }
    let name = PackageName::parse(decl.name).map_err(|error| fail(error.to_string()))?;
    let empty = Schema::default();
    AuditSet::checked(schema.unwrap_or(&empty), &audit_registrations(&name, decl)).map(|_| ()).map_err(|error| fail(error.reason))
}

/// `^[0-9]{4}_[a-z0-9_]+\.sql$`; the number.
fn migration_number(name: &str) -> Option<u32> {
    let stem = name.strip_suffix(".sql")?;
    let (number, word) = stem.split_at_checked(4)?;
    let word = word.strip_prefix('_')?;
    let valid = number.bytes().all(|b| b.is_ascii_digit())
        && !word.is_empty()
        && word.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_'));
    if valid { number.parse().ok() } else { None }
}

fn check_migrations(ctx: &Ctx, decl: &PackageDecl) -> Checked<()> {
    let fail = |message: String| ctx.err("manifest_migration", "migrations", message);
    if decl.migrations.len() > MAX_ENTRIES {
        return Err(fail(format!("more than {MAX_ENTRIES} migrations")));
    }
    let mut last = None;
    for migration in decl.migrations {
        let Some(number) = migration_number(migration.name) else {
            return Err(fail(format!("\"{}\" must match ^[0-9]{{4}}_[a-z0-9_]+\\.sql$", clip(migration.name))));
        };
        if last.is_some_and(|last| number <= last) {
            return Err(fail(format!("\"{}\" does not come after the migration before it", migration.name)));
        }
        last = Some(number);
        if !migration.sql.starts_with(MIGRATION_HEADER) {
            return Err(fail(format!("\"{}\" does not start with \"{MIGRATION_HEADER}\"", migration.name)));
        }
    }
    Ok(())
}
