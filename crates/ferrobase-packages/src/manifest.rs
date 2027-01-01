//! The compiled manifest (spec 5.1) and its validator (spec 5.3).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use ferrobase_data::PackageName;

use crate::npm::NpmName;
use crate::npm::git::{GitRepo, GitSpec};
use crate::rust::duration_ms;
use crate::version::{PackageVersion, VersionRange};

/// The `formatVersion` of the compiled manifest (spec 5.1). **\[hard\]**
pub const MANIFEST_FORMAT: u32 = 1;

/// A JS package or a Rust package (spec 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PackageKind {
    /// TypeScript in the app (`manifest.ts`).
    Js,
    /// A crate of the binary (sub-part 4b).
    Rust,
}

/// The type of a setting of a package (spec 5.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConfigType {
    /// A text.
    String,
    /// An integer that fits `i64`.
    Int,
    /// A boolean.
    Bool,
    /// A duration, written as a text (4b parses it).
    Duration,
}

/// A setting of a package: it becomes `pkg.<name>.<key>` in 4b.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConfigKey {
    /// The type.
    #[serde(rename = "type")]
    pub key_type: ConfigType,
    /// The default, of the JSON type of `key_type` (`duration`: a text, which 4b parses).
    #[serde(default)]
    pub default: Option<serde_json::Value>,
    /// One line, 1 to 200 characters.
    pub description: String,
}

/// A secret setting of a package.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SecretKey {
    /// One line, 1 to 200 characters.
    pub description: String,
}

/// What a package asks for (spec 16.3; checked in 4f).
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Capabilities {
    /// Host patterns: `api.example.com`, `*.example.com` or `*`.
    #[serde(default)]
    pub fetch: Vec<String>,
    /// Raw SQL with full authority. A manifest can give only `true`.
    #[serde(default)]
    pub sql: bool,
    /// Listener names (`^[a-z][a-z0-9-]{0,31}$`).
    #[serde(default)]
    pub listen: Vec<String>,
}

/// The most origins of `csp.connectSrc` (plan G73).
pub const MAX_CONNECT_SRC: usize = 16;

/// The schemes of an origin of `csp.connectSrc`.
pub const CONNECT_SCHEMES: [&str; 4] = ["https", "wss", "http", "ws"];

/// What a package adds to the Content Security Policy of the app HTML (plan G73).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ManifestCsp {
    /// The origins that join `connect-src`: `scheme://host[:port]` in lowercase, each once, at most
    /// [`MAX_CONNECT_SRC`].
    ///
    /// A stored manifest reads this list without a check: one bad row must not stop `serve` or block its own
    /// uninstall, and the origins of a policy come from the manifest compiled again at start.
    #[serde(default)]
    pub connect_src: Vec<String>,
}

/// The origins of `list` in lowercase, in their order: at most [`MAX_CONNECT_SRC`], each a strict origin of
/// [`CONNECT_SCHEMES`], each once. The error is the message of the first wrong entry.
fn connect_origins(list: &[String]) -> Result<Vec<String>, String> {
    if list.len() > MAX_CONNECT_SRC {
        return Err(format!("more than {MAX_CONNECT_SRC} entries"));
    }
    let mut origins = Vec::with_capacity(list.len());
    for entry in list {
        let Some(origin) = ferrobase_js::pages::web_origin(entry, &CONNECT_SCHEMES) else {
            return Err(format!(
                "\"{}\" is not an origin: use https, wss, http or ws, a host and an optional port, with no path",
                clip(entry)
            ));
        };
        if origins.contains(&origin) {
            return Err(format!("\"{}\" is given two times", clip(entry)));
        }
        origins.push(origin);
    }
    Ok(origins)
}

/// One entry of the app's navigation.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Nav {
    /// The text of the entry, 1 to 64 characters.
    pub label: String,
    /// The icon name, 1 to 64 bytes of `[a-z0-9-]`.
    pub icon: String,
    /// The place in the navigation.
    pub order: i64,
}

/// One settings screen.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SettingsScreen {
    /// The id, `^[a-z][a-z0-9-]{0,31}$`, unique in the package.
    pub id: String,
    /// The text of the screen, 1 to 64 characters.
    pub label: String,
    /// The component path, relative to the client source.
    pub component: String,
}

/// The client parts of a package (spec 5.2; used in 4e).
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ClientParts {
    /// The directory of the routes.
    pub routes: Option<String>,
    /// The navigation entry.
    pub nav: Option<Nav>,
    /// The settings screens.
    #[serde(default)]
    pub settings: Vec<SettingsScreen>,
    /// The directory of the help topics.
    pub help: Option<String>,
    /// The help tokens of the package, by token name (`client.helpTokens`).
    #[serde(default)]
    pub help_tokens: BTreeMap<String, HelpTokenSource>,
    /// The slots that the package declares (`client.slotTypes`): the type of each, `<path>#<Type>`, by slot name.
    #[serde(default)]
    pub slot_types: BTreeMap<String, String>,
    /// The entries that the package gives to slots (`client.slots`), by `<definer>.<name>`.
    #[serde(default, deserialize_with = "slots_of_input")]
    pub slots: BTreeMap<String, Vec<SlotEntry>>,
    /// The directory of the public routes (`client.publicRoutes`), the pages that open with no session. It has no
    /// default: a default name would make a directory public in silence. A stored text of an older binary has none.
    #[serde(default)]
    pub public_routes: Option<String>,
    /// The client-only folders (`client.only`), relative to the package, with no trailing `/`: server code may not import
    /// a file in one. No key is no folder. A stored text of an older binary has none.
    #[serde(default)]
    pub only: Vec<String>,
}

/// One entry that a package gives to a slot.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SlotEntry {
    /// The module path, relative to the package.
    pub module: String,
    /// The place in the slot; default 0.
    #[serde(default)]
    pub order: i64,
}

/// A value of `client.slots` as a manifest gives it: one entry or a list.
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum SlotValue {
    One(SlotInput),
    Many(Vec<SlotInput>),
}

/// An entry as a manifest gives it: a path, or an object.
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum SlotInput {
    Path(String),
    Entry(SlotEntry),
}

impl From<SlotInput> for SlotEntry {
    fn from(input: SlotInput) -> Self {
        match input {
            SlotInput::Path(module) => SlotEntry { module, order: 0 },
            SlotInput::Entry(entry) => entry,
        }
    }
}

/// Reads `client.slots` in each input form; the compiled form, a list of objects, is one of them.
fn slots_of_input<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<BTreeMap<String, Vec<SlotEntry>>, D::Error> {
    let values: BTreeMap<String, SlotValue> = serde::Deserialize::deserialize(deserializer)?;
    Ok(values
        .into_iter()
        .map(|(key, value)| {
            let entries = match value {
                SlotValue::One(input) => vec![input.into()],
                SlotValue::Many(inputs) => inputs.into_iter().map(SlotEntry::from).collect(),
            };
            (key, entries)
        })
        .collect())
}

/// Where the value of a help token comes from (ruling 23): a `string` key of the package's own `config`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HelpTokenSource {
    /// The key of `config`.
    pub setting: String,
}

/// The compiled manifest (spec 5.1, ruling 6 of plan 4a-1). **\[hard\]** The keys are written in this order, each always
/// but `routeMemoryMb`, which is written only when it has a value.
///
/// `migrations` is `None` (`null`) when the manifest gives no path and the directory `migrations` is absent
/// (ruling 6: a path that the manifest omits gets its default only when the file or directory exists).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CompiledManifest {
    /// Always [`MANIFEST_FORMAT`].
    pub format_version: u32,
    /// The kind.
    pub kind: PackageKind,
    /// The package name; it equals its directory.
    pub name: String,
    /// The version text.
    pub version: String,
    /// One line, 1 to 200 characters.
    pub description: String,
    /// The ranges by package name; `ferrobase` is the range of the binary.
    pub peer_versions: BTreeMap<String, String>,
    /// The peers that may be absent.
    pub optional_peers: Vec<String>,
    /// The source of each peer that the server may install, by package name: an npm name, or a git spec.
    pub peer_sources: BTreeMap<String, String>,
    /// The schema file.
    pub schema: Option<String>,
    /// The migrations directory.
    pub migrations: Option<String>,
    /// The server entry file.
    pub server: Option<String>,
    /// The seed file.
    pub seed: Option<String>,
    /// The settings.
    pub config: BTreeMap<String, ConfigKey>,
    /// The secret settings.
    pub secrets: BTreeMap<String, SecretKey>,
    /// What the package asks for.
    pub capabilities: Capabilities,
    /// The origins that the package adds to the policy of the app HTML. A stored manifest with no `csp` adds none
    /// (ruling C2).
    #[serde(default)]
    pub csp: ManifestCsp,
    /// The client parts.
    pub client: ClientParts,
    /// The native modules of the client.
    pub native_modules: Vec<String>,
    /// The memory limit of the call of each route and `rpc.define` function of the package, in MiB (`routeMemoryMb`);
    /// `None` keeps the memory of a
    /// call of a shared thread (`--shared-call-memory-mb`). The only key that a manifest with no value leaves out, so that
    /// it stores the JSON of an older binary (ruling 26 of user-sql-read).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_memory_mb: Option<u32>,
}

impl CompiledManifest {
    /// The JSON text that `_packages.manifest` stores.
    ///
    /// # Errors
    /// `serde_json`'s error (it cannot happen for this type; the caller maps it to `storage`).
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    /// The required peers: each key of `peer_versions` but `ferrobase` and the optional peers.
    #[must_use]
    pub fn required_peers(&self) -> Vec<&str> {
        self.peer_versions
            .keys()
            .map(String::as_str)
            .filter(|key| *key != "ferrobase" && !self.optional_peers.iter().any(|optional| optional == key))
            .collect()
    }
}

/// Why a manifest is refused. `file` is `packages/<directory>/manifest.ts`; `field` is the JSON path (`peerVersions.mail`),
/// or `""` for the whole manifest.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{code}: {file}, field \"{field}\": {message}")]
pub struct ManifestError {
    /// The code of spec 5.3 and ruling 8.
    pub code: &'static str,
    /// The directory name of the package.
    pub package: String,
    /// `packages/<directory>/manifest.ts`.
    pub file: String,
    /// The JSON path of the field, or `""`.
    pub field: String,
    /// What is wrong.
    pub message: String,
}

/// Validates the JSON text `json` (the default export of `packages/<directory>/manifest.ts`, as the pure evaluation
/// gives it) for the package directory `dir` whose name is `directory`, and gives the compiled manifest.
///
/// # Errors
/// The first [`ManifestError`] (ruling 7).
pub fn compile_js(dir: &Path, directory: &str, json: &str) -> Result<CompiledManifest, ManifestError> {
    let ctx = Ctx { directory, file: format!("packages/{directory}/manifest.ts") };
    let raw = ctx.parse(json)?;

    check_name(&ctx, &raw.name)?;
    let version = PackageVersion::parse(&raw.version).map_err(|error| ctx.err(error.code(), "version", error.to_string()))?;
    check_description(&ctx, "description", &raw.description)?;
    let peer_versions = check_peers(&ctx, &raw.name, raw.peer_versions)?;
    let optional_peers = check_optional_peers(&ctx, &peer_versions, raw.optional_peers.unwrap_or_default())?;
    let peer_sources = check_peer_sources(&ctx, &peer_versions, raw.peer_sources.unwrap_or_default())?;

    let root = dir.canonicalize().map_err(|_| ctx.err("manifest_path", "", "the package directory cannot be read"))?;
    let schema = ctx.path(&root, "schema", raw.schema, "schema.ts", false)?;
    let migrations = ctx.path(&root, "migrations", raw.migrations, "migrations", true)?;
    let server = ctx.path(&root, "server", raw.server, "server/index.ts", false)?;
    let seed = ctx.path(&root, "seed", raw.seed, "seed.ts", false)?;
    let mut client = raw.client.unwrap_or_default();
    client.routes = ctx.path(&root, "client.routes", client.routes, "routes", true)?;
    client.help = ctx.path(&root, "client.help", client.help, "help", true)?;
    client.public_routes = ctx.path(&root, "client.publicRoutes", client.public_routes, "", true)?;
    client.only = client_only_paths(&ctx, &root, &client.only)?;
    check_routes_apart_on_disk(&ctx, &root, &client)?;
    let starts =
        ServerStarts { schema: schema.as_deref(), seed: seed.as_deref(), server: server.as_deref(), migrations: migrations.as_deref() };

    let config = raw.config.unwrap_or_default();
    let secrets = raw.secrets.unwrap_or_default();
    check_settings(&ctx, &config, &secrets)?;
    let capabilities = check_capabilities(&ctx, raw.capabilities.unwrap_or_default())?;
    let csp = check_csp(&ctx, raw.csp.unwrap_or_default())?;
    check_client(&ctx, &client, &config, &starts)?;
    check_client_only_on_disk(&ctx, &root, &client.only, &starts)?;
    let native_modules = check_native_modules(&ctx, raw.native_modules.unwrap_or_default())?;
    // The operator maximum (`--call-memory-max-mb`) is not known here: the package operation checks it.
    if raw.route_memory_mb == Some(0) {
        return Err(ctx.err("manifest_field", "routeMemoryMb", "must be a whole number of MiB of at least 1"));
    }

    Ok(CompiledManifest {
        format_version: MANIFEST_FORMAT,
        kind: PackageKind::Js,
        name: raw.name,
        version: version.as_str().to_string(),
        description: raw.description,
        peer_versions,
        optional_peers,
        peer_sources,
        schema,
        migrations,
        server,
        seed,
        config,
        secrets,
        capabilities,
        csp,
        client,
        native_modules,
        route_memory_mb: raw.route_memory_mb,
    })
}

const MAX_DESCRIPTION_CHARS: usize = 200;
const MAX_LABEL_CHARS: usize = 64;
const MAX_PATH_BYTES: usize = 255;
const MAX_NATIVE_MODULE_BYTES: usize = 214;
/// Longest text that a message repeats; an input is never echoed whole.
const MAX_ECHO_CHARS: usize = 120;

/// The input of `compile_js`: the fields of spec 5.2, each as the manifest gives it. An absent field is `None`.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawManifest {
    name: String,
    version: String,
    description: String,
    peer_versions: Option<BTreeMap<String, String>>,
    optional_peers: Option<Vec<String>>,
    peer_sources: Option<BTreeMap<String, String>>,
    schema: Option<String>,
    migrations: Option<String>,
    server: Option<String>,
    seed: Option<String>,
    config: Option<BTreeMap<String, ConfigKey>>,
    secrets: Option<BTreeMap<String, SecretKey>>,
    capabilities: Option<RawCapabilities>,
    #[serde(default)]
    csp: Option<RawCsp>,
    client: Option<ClientParts>,
    native_modules: Option<Vec<String>>,
    route_memory_mb: Option<u32>,
}

/// `capabilities` as given: `sql` keeps `false` apart from absent, so that a given `false` can be refused.
#[derive(Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawCapabilities {
    #[serde(default)]
    fetch: Vec<String>,
    sql: Option<bool>,
    #[serde(default)]
    listen: Vec<String>,
}

/// `csp` as given; each origin is checked by `check_csp`.
#[derive(Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawCsp {
    #[serde(default)]
    connect_src: Vec<String>,
}

type Checked<T> = Result<T, ManifestError>;

/// The package whose manifest is checked.
pub(crate) struct Ctx<'a> {
    /// The package directory (`ManifestError::package`).
    pub(crate) directory: &'a str,
    /// The file that the error names: `packages/<directory>/manifest.ts`, or `rust:<crate>`.
    pub(crate) file: String,
}

impl Ctx<'_> {
    pub(crate) fn err(&self, code: &'static str, field: &str, message: impl Into<String>) -> ManifestError {
        ManifestError {
            code,
            package: self.directory.to_string(),
            file: self.file.clone(),
            field: clip(field),
            message: clip(&message.into()),
        }
    }

    fn parse(&self, json: &str) -> Checked<RawManifest> {
        // The parse keeps its own deserializer for the path of a field in an error, so the token check runs first.
        ferrobase_json::check_text(json.as_bytes()).map_err(|error| self.err("manifest_field", "", error.to_string()))?;
        let mut deserializer = serde_json::Deserializer::from_str(json);
        let raw: RawManifest = serde_path_to_error::deserialize(&mut deserializer).map_err(|error| self.serde_error(&error))?;
        deserializer.end().map_err(|error| self.err("manifest_field", "", error.to_string()))?;
        Ok(raw)
    }

    /// The field of a serde error is its path (`client.nav.order`); for an unknown or a missing field the path is the
    /// parent and the field is added to it. The message is clipped by value, never as a whole: the name of the field
    /// and the list of the expected fields stay whole.
    fn serde_error(&self, error: &serde_path_to_error::Error<serde_json::Error>) -> ManifestError {
        let message = error.inner().to_string();
        let path = error.path().to_string();
        let mut field = if path == "." { String::new() } else { path };
        // The path of an unknown field already ends in its name.
        let named = message.strip_prefix("missing field `").and_then(|rest| rest.split_once('`')).map(|(name, _)| name);
        if let Some(name) = named {
            if !field.is_empty() {
                field.push('.');
            }
            field.push_str(name);
        }
        ManifestError {
            code: "manifest_field",
            package: self.directory.to_string(),
            file: self.file.clone(),
            field: clip(&field),
            message: clip_quoted(&message),
        }
    }

    /// The path of one field: the given one, else the default when it exists with the right kind, else `None`.
    /// An empty `default` means no default.
    fn path(&self, root: &Path, field: &str, given: Option<String>, default: &str, want_dir: bool) -> Checked<Option<String>> {
        if let Some(text) = given {
            return self.check_path(root, field, &text, want_dir).map(Some);
        }
        if default.is_empty() {
            return Ok(None);
        }
        let kind_matches = std::fs::metadata(root.join(default)).is_ok_and(|meta| if want_dir { meta.is_dir() } else { meta.is_file() });
        if kind_matches { self.check_path(root, field, default, want_dir).map(Some) } else { Ok(None) }
    }

    fn check_path(&self, root: &Path, field: &str, text: &str, want_dir: bool) -> Checked<String> {
        // Escaped: a control, line separator or bidi character of the manifest never reaches a terminal or a log raw.
        let fail = |message: &str| self.err("manifest_path", field, format!("{message}: \"{}\"", clip(&text.escape_debug().to_string())));
        if !is_plain_relative(text) {
            return Err(fail("the path is not a relative path of normal parts with / (at most 255 bytes)"));
        }
        let real = root.join(text).canonicalize().map_err(|_| fail("the path does not exist"))?;
        if !real.starts_with(root) {
            return Err(fail("the path leaves the package"));
        }
        let is_expected = std::fs::metadata(&real).is_ok_and(|meta| if want_dir { meta.is_dir() } else { meta.is_file() });
        if !is_expected {
            return Err(fail(if want_dir { "the path is not a directory" } else { "the path is not a regular file" }));
        }
        Ok(text.to_string())
    }
}

/// The first `MAX_ECHO_CHARS` characters of `text`, with `...` when it is longer.
pub(crate) fn clip(text: &str) -> String {
    match text.char_indices().nth(MAX_ECHO_CHARS) {
        Some((end, _)) => format!("{}...", &text[..end]),
        None => text.to_string(),
    }
}

/// `message` with the text inside each pair of `"` or of `` ` `` clipped by `clip`: the value that an error repeats is cut,
/// the words of the error and the names that it lists are not.
fn clip_quoted(message: &str) -> String {
    let mut out = String::with_capacity(message.len());
    let mut chars = message.chars();
    while let Some(c) = chars.next() {
        out.push(c);
        if c != '"' && c != '`' {
            continue;
        }
        let mut inner = String::new();
        let mut escaped = false;
        let mut closed = false;
        for d in chars.by_ref() {
            if d == c && !escaped {
                closed = true;
                break;
            }
            escaped = d == '\\' && !escaped;
            inner.push(d);
        }
        out.push_str(&clip(&inner));
        if closed {
            out.push(c);
        }
    }
    out
}

/// True for a character that a one-line text cannot have: a control character or a line or paragraph separator.
fn is_line_break_or_control(c: char) -> bool {
    c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')
}

/// The most entries of a list or a map of a manifest (`peerVersions`, `config`, `secrets`, `fetch`, `listen`,
/// `settings`, `nativeModules`). The stored manifest and each check stay small.
const MAX_ENTRIES: usize = 256;

pub(crate) fn is_plain_relative(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_PATH_BYTES
        && !text.chars().any(|c| c == '\\' || c.is_control())
        && text.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

pub(crate) fn check_name(ctx: &Ctx, name: &str) -> Checked<()> {
    PackageName::parse(name).map_err(|error| ctx.err("manifest_name", "name", error.to_string()))?;
    if name == ctx.directory {
        return Ok(());
    }
    Err(ctx.err("manifest_name", "name", format!("the name \"{name}\" differs from the directory packages/{}", ctx.directory)))
}

pub(crate) fn check_description(ctx: &Ctx, field: &str, text: &str) -> Checked<()> {
    let length = text.chars().count();
    if (1..=MAX_DESCRIPTION_CHARS).contains(&length) && !text.chars().any(is_line_break_or_control) {
        return Ok(());
    }
    Err(ctx.err("manifest_description", field, "a description is one line of 1 to 200 characters"))
}

fn check_peers(ctx: &Ctx, name: &str, peers: Option<BTreeMap<String, String>>) -> Checked<BTreeMap<String, String>> {
    let peers = peers.ok_or_else(|| ctx.err("manifest_peers", "peerVersions", "a package gives peerVersions with the key ferrobase"))?;
    if peers.len() > MAX_ENTRIES {
        return Err(ctx.err("manifest_peers", "peerVersions", format!("peerVersions has more than {MAX_ENTRIES} entries")));
    }
    if !peers.contains_key("ferrobase") {
        return Err(ctx.err("manifest_peers", "peerVersions", "peerVersions has no key ferrobase (the range of the binary)"));
    }
    for (key, range) in &peers {
        if key != "ferrobase" {
            PackageName::parse(key)
                .map_err(|error| ctx.err("manifest_peers", "peerVersions", format!("a peer name is not valid: {error}")))?;
            if key == name {
                return Err(ctx.err("manifest_peers", "peerVersions", "a package cannot be its own peer"));
            }
        }
        VersionRange::parse(range).map_err(|error| ctx.err(error.code(), &format!("peerVersions.{key}"), error.to_string()))?;
    }
    Ok(peers)
}

fn check_optional_peers(ctx: &Ctx, peers: &BTreeMap<String, String>, optional: Vec<String>) -> Checked<Vec<String>> {
    let mut seen = BTreeSet::new();
    for peer in &optional {
        let message = if peer == "ferrobase" {
            "ferrobase is not a package; it cannot be optional"
        } else if !peers.contains_key(peer) {
            "an optional peer must be a key of peerVersions"
        } else if !seen.insert(peer.as_str()) {
            "an optional peer is given one time"
        } else {
            continue;
        };
        return Err(ctx.err("manifest_peers", "optionalPeers", format!("{message}: \"{}\"", clip(peer))));
    }
    Ok(optional)
}

fn check_peer_sources(ctx: &Ctx, peers: &BTreeMap<String, String>, sources: BTreeMap<String, String>) -> Checked<BTreeMap<String, String>> {
    if sources.len() > MAX_ENTRIES {
        return Err(ctx.err("manifest_peer_sources", "peerSources", format!("peerSources has more than {MAX_ENTRIES} entries")));
    }
    // The peer that gave each source first: one npm name (or git repo and directory) is one package, and the build and
    // `ferrobase types` would pick other peers of a duplicate (final review I2 of plan package-imports).
    let mut givers = BTreeMap::new();
    for (peer, source) in &sources {
        let field = format!("peerSources.{}", clip(peer));
        if peer == "ferrobase" {
            // The npm text is the text of npm before git.
            let what = if matches!(GitSpec::parse_top(source), Ok(Some(_))) { "source" } else { "npm name" };
            return Err(ctx.err("manifest_peer_sources", &field, format!("ferrobase is not a package; it has no {what}")));
        }
        if !peers.contains_key(peer) {
            return Err(ctx.err("manifest_peer_sources", &field, "a peer source must be a key of peerVersions"));
        }
        // A git spec has a prefix (RL10); any other text is an npm name, keyed and named as before git.
        let git = GitSpec::parse_top(source)
            .map_err(|error| ctx.err("manifest_peer_sources", &field, format!("the git spec is not valid: {}", error.message)))?;
        // The key is the location of a git spec, whatever its spelling and commit, else the text that the message shows.
        let (key, shown, what) = match git {
            Some(spec) => {
                let location = GitRepo::spec_location(&spec);
                let text = if location.is_some() { String::new() } else { source.clone() };
                ((location, text), source.clone(), "git spec")
            }
            None => {
                let parsed = NpmName::parse(source)
                    .map_err(|error| ctx.err("manifest_peer_sources", &field, format!("the npm name is not valid: {error}")))?;
                let name = parsed.as_str().to_string();
                ((None, name.clone()), name, "npm name")
            }
        };
        if let Some(first) = givers.insert(key, peer) {
            // `ctx.err` cuts the whole message, so the source is not cut here.
            let message = format!("the peers \"{}\" and \"{}\" have one {what} {shown}; give each peer its own", clip(first), clip(peer));
            return Err(ctx.err("manifest_peer_sources", &field, message));
        }
    }
    Ok(sources)
}

/// The most parts of a setting key (ruling 2 of plan mail-2).
const MAX_KEY_PARTS: usize = 3;
/// The most bytes of a setting key.
const MAX_KEY_BYTES: usize = 48;

/// 1 to 3 parts of `[a-z][a-zA-Z0-9]*` joined by `.`, at most 48 bytes (`relay.host`, `queue.perDomain`). The same form is
/// in `is_package_key` of `ferrobase-config` (the registry) and in `is_setting_key` of `ferrobase-build` (help): neither
/// crate depends on this one, so a change of the form changes all three.
fn is_setting_key(key: &str) -> bool {
    key.len() <= MAX_KEY_BYTES
        && key.split('.').count() <= MAX_KEY_PARTS
        && key.split('.').all(|part| {
            let mut bytes = part.bytes();
            matches!(bytes.next(), Some(b'a'..=b'z')) && bytes.all(|b| b.is_ascii_alphanumeric())
        })
}

pub(crate) fn check_settings(ctx: &Ctx, config: &BTreeMap<String, ConfigKey>, secrets: &BTreeMap<String, SecretKey>) -> Checked<()> {
    let check_key = |section: &str, key: &str| {
        if is_setting_key(key) {
            return Ok(());
        }
        Err(ctx.err(
            "manifest_key",
            section,
            format!(
                "the key \"{}\" must be 1 to {MAX_KEY_PARTS} parts of [a-z][a-zA-Z0-9]* joined by \".\", at most {MAX_KEY_BYTES} bytes",
                clip(key)
            ),
        ))
    };
    for (section, count) in [("config", config.len()), ("secrets", secrets.len())] {
        if count > MAX_ENTRIES {
            return Err(ctx.err("manifest_key", section, format!("{section} has more than {MAX_ENTRIES} keys")));
        }
    }
    for (key, setting) in config {
        check_key("config", key)?;
        let field = format!("config.{key}");
        if let Some(default) = &setting.default {
            let fits = match setting.key_type {
                ConfigType::String => default.is_string(),
                ConfigType::Duration => default.as_str().is_some_and(|text| duration_ms(text).is_some()),
                ConfigType::Int => default.as_i64().is_some(),
                ConfigType::Bool => default.is_boolean(),
            };
            if !fits {
                let want = if setting.key_type == ConfigType::Duration {
                    "the default of a duration is a text of 1 to 12 digits and ms, s, m, h or d (250ms, 30s, 5m, 2h, 7d)"
                } else {
                    "the default does not have the JSON type of the key"
                };
                return Err(ctx.err("manifest_key", &format!("{field}.default"), want));
            }
        }
        check_description(ctx, &format!("{field}.description"), &setting.description)?;
    }
    for (key, secret) in secrets {
        check_key("secrets", key)?;
        check_description(ctx, &format!("secrets.{key}.description"), &secret.description)?;
    }
    if let Some(key) = config.keys().find(|key| secrets.contains_key(*key)) {
        return Err(ctx.err("manifest_key", &format!("secrets.{key}"), "a key is in config and in secrets"));
    }
    // The registry refuses this at the start too; the check here shows it at build time (ruling 2 of plan mail-2).
    let keys: Vec<(&str, &String)> = config.keys().map(|key| ("config", key)).chain(secrets.keys().map(|key| ("secrets", key))).collect();
    for (section, inner) in &keys {
        if let Some((_, outer)) =
            keys.iter().find(|(_, outer)| inner.strip_prefix(outer.as_str()).is_some_and(|rest| rest.starts_with('.')))
        {
            let message = format!("the key \"{}\" is below the key \"{}\", which holds a value", clip(inner), clip(outer));
            return Err(ctx.err("manifest_key", &format!("{section}.{inner}"), message));
        }
    }
    Ok(())
}

fn is_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && label.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
                && !label.starts_with('-')
                && !label.ends_with('-')
        })
}

/// `^[a-z][a-z0-9]{0,max-1}$`, and with `dash` also `-` after the first character.
fn is_lower_name(text: &str, max: usize, dash: bool) -> bool {
    let mut bytes = text.bytes();
    text.len() <= max
        && matches!(bytes.next(), Some(b'a'..=b'z'))
        && bytes.all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9') || (dash && b == b'-'))
}

/// `^[a-z][a-z0-9-]{0,31}$`: the one rule for a listener name, in a manifest and in the decl of a Rust package. It is
/// `ferrobase_data::is_listener_name`, which `listeners.define` of server code also uses.
#[must_use]
pub fn is_listener_name(text: &str) -> bool {
    ferrobase_data::is_listener_name(text)
}

/// `^[a-z][a-z0-9-]{0,31}$`: the rule for the name of a help token (ruling 23 of plan 4e), the rule of a listener name.
#[must_use]
pub fn is_help_token_name(text: &str) -> bool {
    is_listener_name(text)
}

/// The capabilities of a Rust package, checked by the rules of a JS manifest.
pub(crate) fn capabilities_of(ctx: &Ctx, fetch: Vec<String>, sql: bool, listen: Vec<String>) -> Checked<Capabilities> {
    check_capabilities(ctx, RawCapabilities { fetch, sql: sql.then_some(true), listen })
}

fn check_capabilities(ctx: &Ctx, raw: RawCapabilities) -> Checked<Capabilities> {
    let fail = |field: &str, message: &str| ctx.err("manifest_capability", field, message);
    for (field, count) in [("capabilities.fetch", raw.fetch.len()), ("capabilities.listen", raw.listen.len())] {
        if count > MAX_ENTRIES {
            return Err(fail(field, &format!("more than {MAX_ENTRIES} entries")));
        }
    }
    let mut seen = BTreeSet::new();
    for entry in &raw.fetch {
        if entry != "*" && !is_host(entry.strip_prefix("*.").unwrap_or(entry)) {
            return Err(fail("capabilities.fetch", &format!("\"{}\" is not *, a host or *.host", clip(entry))));
        }
        if !seen.insert(entry.as_str()) {
            return Err(fail("capabilities.fetch", &format!("\"{}\" is given two times", clip(entry))));
        }
    }
    if raw.sql == Some(false) {
        return Err(fail("capabilities.sql", "give sql: true or omit it"));
    }
    let mut seen = BTreeSet::new();
    for name in &raw.listen {
        if !is_listener_name(name) {
            return Err(fail("capabilities.listen", &format!("\"{}\" must match ^[a-z][a-z0-9-]{{0,31}}$", clip(name))));
        }
        if !seen.insert(name.as_str()) {
            return Err(fail("capabilities.listen", &format!("\"{name}\" is given two times")));
        }
    }
    Ok(Capabilities { fetch: raw.fetch, sql: raw.sql.unwrap_or(false), listen: raw.listen })
}

/// `csp` (plan G73): the origins of `connectSrc` in lowercase, each once.
fn check_csp(ctx: &Ctx, raw: RawCsp) -> Checked<ManifestCsp> {
    let connect_src = connect_origins(&raw.connect_src).map_err(|message| ctx.err("manifest_csp", "csp.connectSrc", message))?;
    Ok(ManifestCsp { connect_src })
}

fn is_label(text: &str) -> bool {
    (1..=MAX_LABEL_CHARS).contains(&text.chars().count()) && !text.chars().any(is_line_break_or_control)
}

fn is_component(text: &str) -> bool {
    (1..=MAX_PATH_BYTES).contains(&text.len())
        && text.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'/' | b'-'))
        && !text.starts_with('/')
        && text.split('/').all(|part| !matches!(part, "." | ".."))
}

/// A part that starts with `.` or is `node_modules` (ruling 31): such a file must never reach a client bundle.
fn has_hidden_part(text: &str) -> bool {
    text.split('/').any(|part| part.starts_with('.') || part == "node_modules")
}

fn check_help_tokens(ctx: &Ctx, client: &ClientParts, config: &BTreeMap<String, ConfigKey>) -> Checked<()> {
    if client.help_tokens.len() > MAX_ENTRIES {
        return Err(ctx.err("manifest_client", "client.helpTokens", format!("more than {MAX_ENTRIES} tokens")));
    }
    for (token, source) in &client.help_tokens {
        let field = format!("client.helpTokens.{}", clip(token));
        let message = if !is_help_token_name(token) {
            "a token name must match ^[a-z][a-z0-9-]{0,31}$"
        } else if token == "server-host" {
            "server-host is a built-in token"
        } else if !config.get(&source.setting).is_some_and(|key| key.key_type == ConfigType::String) {
            "the setting must be a string key of config"
        } else {
            continue;
        };
        return Err(ctx.err("manifest_client", &field, message));
    }
    Ok(())
}

/// The most slots that a package declares, and the most slot keys that it gives entries to.
const MAX_SLOTS: usize = 64;
/// The most entries that a package gives to one slot.
const MAX_SLOT_ENTRIES: usize = 16;
/// The bound of `order` of a slot entry, each way.
const MAX_SLOT_ORDER: i64 = 1_000_000;

/// `^[a-z][a-zA-Z0-9]{0,63}$`: the name rule of RPC names and registries.
fn is_slot_name(text: &str) -> bool {
    let mut bytes = text.bytes();
    text.len() <= 64 && matches!(bytes.next(), Some(b'a'..=b'z')) && bytes.all(|b| b.is_ascii_alphanumeric())
}

/// `^[A-Za-z_$][A-Za-z0-9_$]{0,127}$`: the name of an exported type. `ferrobase types` checks it again before the name
/// enters TypeScript.
#[must_use]
pub fn is_type_name(text: &str) -> bool {
    let mut bytes = text.bytes();
    text.len() <= 128
        && matches!(bytes.next(), Some(b'A'..=b'Z' | b'a'..=b'z' | b'_' | b'$'))
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$'))
}

/// A file of the package that a slot names: the rule of a settings `component`, and no empty part (`a//b`, `a/`).
fn is_client_file(text: &str) -> bool {
    is_component(text) && !has_hidden_part(text) && !text.split('/').any(str::is_empty)
}

fn check_slot_types(ctx: &Ctx, slot_types: &BTreeMap<String, String>) -> Checked<()> {
    if slot_types.len() > MAX_SLOTS {
        return Err(ctx.err("manifest_client", "client.slotTypes", format!("more than {MAX_SLOTS} slots")));
    }
    for (name, target) in slot_types {
        let field = format!("client.slotTypes.{}", clip(name));
        let message = if !is_slot_name(name) {
            "a slot name must match ^[a-z][a-zA-Z0-9]{0,63}$"
        } else if !target.split_once('#').is_some_and(|(path, type_name)| is_client_file(path) && is_type_name(type_name)) {
            "a slot type is <path>#<Type>: a file of the package and the name of a type that it exports"
        } else {
            continue;
        };
        return Err(ctx.err("manifest_client", &field, message));
    }
    Ok(())
}

/// `<definer>.<name>`: a package name and a slot name.
fn is_slot_key(key: &str) -> bool {
    key.split_once('.').is_some_and(|(definer, name)| PackageName::parse(definer).is_ok() && is_slot_name(name))
}

fn check_slots(ctx: &Ctx, slots: &BTreeMap<String, Vec<SlotEntry>>) -> Checked<()> {
    if slots.len() > MAX_SLOTS {
        return Err(ctx.err("manifest_client", "client.slots", format!("more than {MAX_SLOTS} slot keys")));
    }
    for (key, entries) in slots {
        let field = format!("client.slots.{}", clip(key));
        if !is_slot_key(key) {
            return Err(ctx.err(
                "manifest_client",
                &field,
                "a slot key is <package>.<name>, and the name must match ^[a-z][a-zA-Z0-9]{0,63}$",
            ));
        }
        if !(1..=MAX_SLOT_ENTRIES).contains(&entries.len()) {
            return Err(ctx.err("manifest_client", &field, format!("a slot key needs 1 to {MAX_SLOT_ENTRIES} entries")));
        }
        let mut seen = BTreeSet::new();
        for (index, entry) in entries.iter().enumerate() {
            let (part, message) = if !is_client_file(&entry.module) {
                (
                    "module",
                    "a module is 1 to 255 bytes of A-Z, a-z, 0-9, _, ., / and -, with no leading / and no part that starts with . or is node_modules",
                )
            } else if !seen.insert(entry.module.as_str()) {
                ("module", "a module is given two times for one slot")
            } else if !(-MAX_SLOT_ORDER..=MAX_SLOT_ORDER).contains(&entry.order) {
                ("order", "an order is -1000000 to 1000000")
            } else {
                continue;
            };
            return Err(ctx.err("manifest_client", &format!("{field}[{index}].{part}"), message));
        }
    }
    Ok(())
}

/// The message of `client.routes` and `client.publicRoutes` that are one directory, or one inside the other.
const ROUTES_NOT_APART: &str =
    "the public routes and the routes must be two directories, neither inside the other: a file of both would open as a public page";

/// Whether the relative paths `a` and `b` are one directory, or one is inside the other, by their parts.
fn nested(a: &str, b: &str) -> bool {
    let (a, b): (Vec<&str>, Vec<&str>) = (a.split('/').collect(), b.split('/').collect());
    a.starts_with(&b) || b.starts_with(&a)
}

/// `client.routes` and `client.publicRoutes` of a JS package are apart as real directories too: a link inside the
/// package can give one directory two names (the security checklist of plan package-mounts).
fn check_routes_apart_on_disk(ctx: &Ctx, root: &Path, client: &ClientParts) -> Checked<()> {
    let (Some(routes), Some(public)) = (&client.routes, &client.public_routes) else { return Ok(()) };
    let real =
        |field: &str, path: &str| root.join(path).canonicalize().map_err(|_| ctx.err("manifest_path", field, "the path cannot be read"));
    let (routes, public) = (real("client.routes", routes)?, real("client.publicRoutes", public)?);
    if routes.starts_with(&public) || public.starts_with(&routes) {
        return Err(ctx.err("manifest_client", "client.publicRoutes", ROUTES_NOT_APART));
    }
    Ok(())
}

/// The most folders of `client.only` (ruling 11 of plan wrong-side-imports), and of the app's `ferrobase.clientOnly`.
pub const MAX_CLIENT_ONLY: usize = 16;

/// Whether `text` (with no trailing `/`) passes the text tests of a client-only folder: a plain relative path (normal
/// parts, divided by `/`, at most 255 bytes) with no part that starts with `.` or is `node_modules`. `client.only` and
/// the app's `ferrobase.clientOnly` take this one rule.
#[must_use]
pub fn is_client_only_text(text: &str) -> bool {
    is_plain_relative(text) && !has_hidden_part(text)
}

/// The folder whose files are each server code (`roots` of the server build): no client-only folder is it, is inside it or
/// holds it.
const SERVER_FOLDER: &str = "server";

/// The message of a client-only folder whose real directory clashes with another folder or a start of the server build.
const CLIENT_ONLY_NOT_APART_ON_DISK: &str = "the real directory of this client-only folder (through a link inside the package) is, holds or is inside another client-only folder, server/ or a start of the server build";

/// The starts of the server build of a JS package, relative to it: no client-only folder may hold one, or the server
/// build would refuse its own start (ruling 11 of plan wrong-side-imports). A Rust package has none to give: its decl
/// names no client-only folder.
#[derive(Default)]
pub(crate) struct ServerStarts<'a> {
    pub(crate) schema: Option<&'a str>,
    pub(crate) seed: Option<&'a str>,
    pub(crate) server: Option<&'a str>,
    /// The migrations folder: its data steps are starts.
    pub(crate) migrations: Option<&'a str>,
}

fn check_client_only_count(ctx: &Ctx, only: &[String]) -> Checked<()> {
    if only.len() > MAX_CLIENT_ONLY {
        return Err(ctx.err("manifest_client", "client.only", format!("more than {MAX_CLIENT_ONLY} folders")));
    }
    Ok(())
}

/// The folders of `client.only` with the one trailing `/` dropped, each a directory inside the package (`check_path`).
fn client_only_paths(ctx: &Ctx, root: &Path, only: &[String]) -> Checked<Vec<String>> {
    check_client_only_count(ctx, only)?;
    only.iter()
        .enumerate()
        .map(|(index, text)| ctx.check_path(root, &format!("client.only[{index}]"), text.strip_suffix('/').unwrap_or(text), true))
        .collect()
}

/// The tests of `client.only` in `check_client`, on the real directories: a link inside the package can give one
/// directory two names (`ui` → `server`).
fn check_client_only_on_disk(ctx: &Ctx, root: &Path, only: &[String], starts: &ServerStarts) -> Checked<()> {
    if only.is_empty() {
        return Ok(());
    }
    // A start that is not on disk holds no file (`server/` need not exist); any other read error refuses (fail closed).
    let real_start = |path: &str| match root.join(path).canonicalize() {
        Ok(real) => Ok(Some(real)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(ctx.err("manifest_path", "client.only", "a start of the server build cannot be read")),
    };
    let mut files = Vec::new();
    for file in [starts.schema, starts.seed, starts.server].into_iter().flatten() {
        files.extend(real_start(file)?);
    }
    let mut dirs = Vec::new();
    for dir in [Some(SERVER_FOLDER), starts.migrations].into_iter().flatten() {
        dirs.extend(real_start(dir)?);
    }
    let mut seen: Vec<PathBuf> = Vec::with_capacity(only.len());
    for (index, folder) in only.iter().enumerate() {
        let field = format!("client.only[{index}]");
        let real = root.join(folder).canonicalize().map_err(|_| ctx.err("manifest_path", &field, "the path cannot be read"))?;
        let apart = |other: &PathBuf| !other.starts_with(&real) && !real.starts_with(other);
        if !seen.iter().all(apart) || files.iter().any(|file| file.starts_with(&real)) || !dirs.iter().all(apart) {
            return Err(ctx.err("manifest_client", &field, CLIENT_ONLY_NOT_APART_ON_DISK));
        }
        seen.push(real);
    }
    Ok(())
}

/// The text tests of `client.only` (ruling 11 of plan wrong-side-imports): no hidden part, no folder twice or inside
/// another, none that is, holds or is inside `server/`, and none that holds a start of the server build.
fn check_client_only(ctx: &Ctx, only: &[String], starts: &ServerStarts) -> Checked<()> {
    let fail = |field: &str, message: &str| ctx.err("manifest_client", field, message);
    check_client_only_count(ctx, only)?;
    let holds = |folder: &str, file: &str| file.split('/').collect::<Vec<_>>().starts_with(&folder.split('/').collect::<Vec<_>>());
    for (index, folder) in only.iter().enumerate() {
        let field = format!("client.only[{index}]");
        if has_hidden_part(folder) {
            return Err(fail(&field, "a path part must not start with . or be node_modules"));
        }
        if only[..index].contains(folder) {
            return Err(fail(&field, "a folder is given two times"));
        }
        if only[..index].iter().any(|other| nested(other, folder)) {
            return Err(fail(&field, "a folder is inside another folder of client.only, or holds one"));
        }
        if nested(folder, SERVER_FOLDER) {
            return Err(fail(
                &field,
                "a client-only folder must not be server, be inside it or hold it: each file of server/ is server code",
            ));
        }
        for (what, start) in
            [("the schema file (schema)", starts.schema), ("the seed (seed)", starts.seed), ("the server entry (server)", starts.server)]
        {
            if start.is_some_and(|file| holds(folder, file)) {
                return Err(fail(&field, &format!("a client-only folder must not hold {what}: the server build starts there")));
            }
        }
        if starts.migrations.is_some_and(|migrations| nested(folder, migrations)) {
            return Err(fail(
                &field,
                "a client-only folder must not be, hold or be inside the migrations folder (migrations): its data steps are server code",
            ));
        }
    }
    Ok(())
}

pub(crate) fn check_client(ctx: &Ctx, client: &ClientParts, config: &BTreeMap<String, ConfigKey>, starts: &ServerStarts) -> Checked<()> {
    let fail = |field: &str, message: &str| ctx.err("manifest_client", field, message);
    if client.settings.len() > MAX_ENTRIES {
        return Err(fail("client.settings", &format!("more than {MAX_ENTRIES} screens")));
    }
    check_client_only(ctx, &client.only, starts)?;
    for (field, path) in [("client.routes", &client.routes), ("client.publicRoutes", &client.public_routes), ("client.help", &client.help)]
    {
        if path.as_deref().is_some_and(has_hidden_part) {
            return Err(fail(field, "a path part must not start with . or be node_modules"));
        }
    }
    if let (Some(routes), Some(public)) = (&client.routes, &client.public_routes)
        && nested(routes, public)
    {
        return Err(fail("client.publicRoutes", ROUTES_NOT_APART));
    }
    check_help_tokens(ctx, client, config)?;
    check_slot_types(ctx, &client.slot_types)?;
    check_slots(ctx, &client.slots)?;
    if let Some(nav) = &client.nav {
        if !is_label(&nav.label) {
            return Err(fail("client.nav.label", "a label is 1 to 64 characters"));
        }
        let icon_ok = (1..=64).contains(&nav.icon.len()) && nav.icon.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'));
        if !icon_ok {
            return Err(fail("client.nav.icon", "an icon is 1 to 64 bytes of a-z, 0-9 and -"));
        }
    }
    let mut ids = BTreeSet::new();
    for (index, screen) in client.settings.iter().enumerate() {
        let field = format!("client.settings[{index}]");
        if !is_label(&screen.label) {
            return Err(fail(&format!("{field}.label"), "a label is 1 to 64 characters"));
        }
        if !is_lower_name(&screen.id, 32, true) {
            return Err(fail(&format!("{field}.id"), "an id must match ^[a-z][a-z0-9-]{0,31}$"));
        }
        if !ids.insert(screen.id.as_str()) {
            return Err(fail(&format!("{field}.id"), "an id is given two times"));
        }
        if !is_component(&screen.component) || has_hidden_part(&screen.component) {
            return Err(fail(
                &format!("{field}.component"),
                "a component is 1 to 255 bytes of A-Z, a-z, 0-9, _, ., / and -, with no leading / and no part that starts with . or is node_modules",
            ));
        }
    }
    Ok(())
}

/// `^[a-z0-9][a-z0-9._-]*$`
fn is_module_part(text: &str) -> bool {
    let mut bytes = text.bytes();
    matches!(bytes.next(), Some(b'a'..=b'z' | b'0'..=b'9')) && bytes.all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-'))
}

/// The name of an npm package: the rule of a native module and of the companion of a Rust package.
pub(crate) fn is_native_module(text: &str) -> bool {
    if text.len() > MAX_NATIVE_MODULE_BYTES {
        return false;
    }
    match text.strip_prefix('@') {
        Some(rest) => rest.split_once('/').is_some_and(|(scope, name)| is_module_part(scope) && is_module_part(name)),
        None => is_module_part(text),
    }
}

pub(crate) fn check_native_modules(ctx: &Ctx, modules: Vec<String>) -> Checked<Vec<String>> {
    if modules.len() > MAX_ENTRIES {
        return Err(ctx.err("manifest_native_module", "nativeModules", format!("more than {MAX_ENTRIES} modules")));
    }
    let mut seen = BTreeSet::new();
    for module in &modules {
        let message = if !is_native_module(module) {
            "is not the name of an npm package (at most 214 bytes)"
        } else if !seen.insert(module.as_str()) {
            "is given two times"
        } else {
            continue;
        };
        return Err(ctx.err("manifest_native_module", "nativeModules", format!("\"{}\" {message}", clip(module))));
    }
    Ok(modules)
}
