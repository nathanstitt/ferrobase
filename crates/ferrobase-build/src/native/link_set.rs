//! One's iOS link set: the feature groups (and SDK frameworks) of One that the JavaScript of an iOS bundle uses.
//!
//! In an iOS release binary, One's pod compiles only the groups that the app's `ios/one-link-set.json` names
//! (`One.podspec`); `one prebuild` writes that file from the APIs that the production bundle uses. A JavaScript update
//! that starts to use another group must not reach a binary that lacks the group's native code. So the iOS fingerprint
//! has a line of the link set (`crate::fingerprint`): a binary's line from `ios/one-link-set.json`, an update's line
//! from its own bundle. An update whose set is not the binary's set has another fingerprint.
//!
//! The analysis is a port of One's own (`one` 2.24.0, `src/cli/iosLinkSetAnalysis.ts`, MIT), node for node, over the
//! `oxc` AST in place of the ESTree form of `oxc-parser`: the bindings of `one` imports, `require('one')` and
//! `await import('one')`; reads of `One`, `iOS`, `UI` and `Android`; member reads, destructuring, JSX members and
//! attributes, property keys, and string and template literals. Each use of a namespace that the analysis cannot
//! follow makes the usage `all` (every group). A module that does not parse counts its keys by text, and every group
//! when it names a `one` entry point. The steps of One's plugin (`src/vite/plugins/iosLinkSetPlugin.ts`) are kept: the
//! modules of the bundle before any transform, not virtual and not in One's own package, each read when
//! `mightUseGroups` is true; a DOM component (a module with the directive `'use dom'`) adds the group `web`; and the SDK
//! frameworks are the framework modules of One's SDK manifest that the bundle's code names.
//!
//! `tools/one-link-set-vectors.mjs` runs One's own code on the cases of
//! `tests/fixture-ota/link-set-vectors.json`, and the test `native_link_set` gives each case to this port.
//!
//! Not ported: One's check that a DOM component has the form that One supports (One stops the build; this build does
//! not make DOM components at all), and One's narrowing of the SDK frameworks to the modules that the app reaches
//! without One's object (One's object imports no framework module, so the narrowing changes nothing for One 2.24.0).
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

use oxc::{
    allocator::Allocator,
    ast::{
        AstKind,
        ast::{
            AccessorProperty, AccessorPropertyType, Argument, AssignmentExpression, AssignmentOperator, AssignmentTarget,
            AssignmentTargetMaybeDefault, AssignmentTargetProperty, AssignmentTargetPropertyIdentifier, AssignmentTargetPropertyProperty,
            AwaitExpression, BindingIdentifier, BindingPattern, BindingProperty, CallExpression, ChainElement, ChainExpression,
            ComputedMemberExpression, Declaration, ExportAllDeclaration, ExportFromDeclaration, ExportSpecifier, Expression,
            ExpressionStatement, FormalParameter, Function, FunctionType, IdentifierName, IdentifierReference, ImportDeclaration,
            ImportDeclarationSpecifier, ImportExpression, ImportMeta, JSXAttribute, JSXAttributeName, JSXClosingElement, JSXElementName,
            JSXIdentifier, JSXMemberExpression, JSXMemberExpressionObject, JSXNamespacedName, JSXOpeningElement, LabelIdentifier,
            MemberExpression, MethodDefinition, MethodDefinitionType, ModuleExportName, NewTarget, ObjectProperty, ParenthesizedExpression,
            PrivateFieldExpression, PropertyDefinition, PropertyDefinitionType, PropertyKey, SimpleAssignmentTarget,
            StaticMemberExpression, StringLiteral, TSAsExpression, TSClassImplements, TSExternalModuleReference, TSGlobalDeclaration,
            TSImportEqualsDeclaration, TSIndexSignature, TSInterfaceDeclaration, TSModuleReference, TSNamespaceExportDeclaration,
            TSNonNullExpression, TSQualifiedName, TSSatisfiesExpression, TSThisParameter, TSType, TSTypeAliasDeclaration, TSTypeAnnotation,
            TSTypeAssertion, TSTypeName, TSTypeParameterDeclaration, TSTypeParameterInstantiation, TemplateLiteral, VariableDeclarator,
        },
    },
    ast_visit::{Visit, walk},
    parser::Parser,
    span::SourceType,
    syntax::scope::ScopeFlags,
};

use rolldown::plugin::PluginContext;

use super::one_members::OneMembers;
use crate::error::BuildError;
use crate::sources::display;

/// The file of the binary's link set, relative to the app (One's `IOS_LINK_SET_FILE`).
pub(crate) const LINK_SET_FILE: &str = "ios/one-link-set.json";

/// The catalog of the groups, in One's package (One's `readCatalog`).
const CATALOG_FILE: &str = "ios-link-set.json";

/// The manifest of One's SDK bindings, in One's package.
const SDK_FILE: &str = "ios-bindings/manifest.json";

/// The group that a DOM component needs (One's plugin, `generateBundle`).
const WEB_GROUP: &str = "web";

/// One's catalog of feature groups (`ios-link-set.json`), as the words that reach each group (One's `catalogNames`).
#[derive(Debug, Clone)]
pub struct LinkCatalog {
    /// The groups, in the order of the catalog.
    groups: Vec<String>,
    /// A key of a group (a modifier, slot, value, hybrid or component name), and its groups.
    keys: HashMap<String, Vec<String>>,
    /// A name read off One's API (a component without `OneNative`, or a `uses` entry), and its groups.
    names: HashMap<String, Vec<String>>,
}

/// What the modules of a bundle use of One's API (One's `LinkSetUsage`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinkUsage {
    /// The names read off the `One` namespace, a platform namespace or the exports of a `one` entry point.
    pub names: BTreeSet<String>,
    /// The keys of groups written as a string or a property name.
    pub keys: BTreeSet<String>,
    /// A namespace was used in a way that the analysis cannot follow: every group.
    pub all: bool,
}

impl LinkUsage {
    fn merge(&mut self, other: LinkUsage) {
        self.names.extend(other.names);
        self.keys.extend(other.keys);
        self.all |= other.all;
    }
}

fn texts(value: Option<&serde_json::Value>, field: &str, group: &str) -> Result<Vec<String>, String> {
    let Some(value) = value else { return Ok(Vec::new()) };
    let list = value.as_array().ok_or_else(|| format!("{group}.{field} is not a list"))?;
    list.iter()
        .map(|item| item.as_str().map(String::from).ok_or_else(|| format!("{group}.{field} holds {item}, which is not a text")))
        .collect()
}

impl LinkCatalog {
    /// The catalog from the text of One's `ios-link-set.json`.
    ///
    /// # Errors
    ///
    /// A text that says what is wrong, when the text is not a catalog.
    pub fn parse(text: &str) -> Result<Self, String> {
        let value: serde_json::Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
        let groups = value.get("groups").and_then(serde_json::Value::as_object).ok_or("it has no object `groups`")?;
        let mut keys: HashMap<String, Vec<String>> = HashMap::new();
        let mut names: HashMap<String, Vec<String>> = HashMap::new();
        for (group, entry) in groups {
            let field = |name: &str| texts(entry.get(name), name, group);
            let components = entry.get("components").ok_or_else(|| format!("{group} has no list `components`"))?;
            let hybrids = entry.get("hybrids").ok_or_else(|| format!("{group} has no list `hybrids`"))?;
            let components = texts(Some(components), "components", group)?;
            let hybrids = texts(Some(hybrids), "hybrids", group)?;
            for name in components.iter().map(|c| c.strip_prefix("OneNative").unwrap_or(c)).chain(field("uses")?.iter().map(String::as_str))
            {
                names.entry(name.to_string()).or_default().push(group.clone());
            }
            for key in [field("modifiers")?, field("slots")?, field("values")?, hybrids, components].into_iter().flatten() {
                keys.entry(key).or_default().push(group.clone());
            }
        }
        Ok(LinkCatalog { groups: groups.keys().cloned().collect(), keys, names })
    }

    /// Whether the catalog has the group `group`.
    #[must_use]
    pub fn has_group(&self, group: &str) -> bool {
        self.groups.iter().any(|g| g == group)
    }

    /// The groups, in the order of the catalog.
    #[must_use]
    pub fn groups(&self) -> &[String] {
        &self.groups
    }

    /// Whether a module can use a group (One's `mightUseGroups`): it names a `one` entry point, or a key of a group
    /// is a whole word of it.
    #[must_use]
    pub fn might_use_groups(&self, code: &str) -> bool {
        names_one_entry(code) || words(code).any(|word| self.keys.contains_key(word))
    }

    /// Reads one module into `usage` (One's `analyzeModule`). `filename` decides the syntax: `.tsx` is TSX, `.ts`,
    /// `.mts` and `.cts` are TypeScript, any other is JavaScript with JSX. `resolves` tells whether One's object
    /// resolves `One.<path>` whole, by the member table of One's member rewrite.
    pub fn analyze_module(&self, code: &str, filename: &str, resolves: &dyn Fn(&[String]) -> bool, usage: &mut LinkUsage) {
        let allocator = Allocator::default();
        let parsed = Parser::new(&allocator, code, super::one_members::source_type(filename)).parse();
        if parsed.fatal_error || parsed.diagnostics.has_errors() {
            if names_one_entry(code) {
                usage.all = true;
            }
            for word in words(code) {
                if self.keys.contains_key(word) {
                    usage.keys.insert(word.to_string());
                }
            }
            return;
        }
        let mut collect = Collect::default();
        collect.visit_program(&parsed.program);
        let mut analysis = Analysis { keys: &self.keys, names: &self.names, resolves, bindings: HashMap::new(), usage };
        analysis.collect(&collect);
        analysis.visit_program(&parsed.program);
    }

    /// The groups that a usage reaches, in the order of the catalog (One's `groupsForUsage`).
    #[must_use]
    pub fn groups_for_usage(&self, usage: &LinkUsage) -> Vec<String> {
        if usage.all {
            return self.groups.clone();
        }
        let mut reached = HashSet::new();
        for name in &usage.names {
            reached.extend(self.names.get(name).into_iter().flatten());
        }
        for key in &usage.keys {
            reached.extend(self.keys.get(key).into_iter().flatten());
        }
        self.groups.iter().filter(|group| reached.contains(group)).cloned().collect()
    }
}

/// Whether a module is a DOM component, as One's `readDOMDirective` finds it: a script (`.[cm]?[jt]sx?`) that parses
/// and whose directive prologue has `'use dom'`.
#[must_use]
pub fn is_dom_component(code: &str, filename: &str) -> bool {
    let script = [".js", ".jsx", ".ts", ".tsx", ".mjs", ".mjsx", ".mts", ".mtsx", ".cjs", ".cjsx", ".cts", ".ctsx"];
    if !code.contains("use dom") || !script.iter().any(|end| filename.ends_with(end)) {
        return false;
    }
    let typescript = [".ts", ".tsx", ".mts", ".mtsx", ".cts", ".ctsx"].iter().any(|end| filename.ends_with(end));
    let kind = match (typescript, filename.ends_with('x')) {
        (true, true) => SourceType::tsx(),
        (true, false) => SourceType::ts(),
        (false, _) => SourceType::jsx(),
    };
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, code, kind).parse();
    !parsed.fatal_error && !parsed.diagnostics.has_errors() && parsed.program.directives.iter().any(|d| d.directive.as_str() == "use dom")
}

/// One's SDK manifest (`ios-bindings/manifest.json`): the generation of the bindings and the framework modules.
#[derive(Debug, Clone)]
pub struct SdkManifest {
    generation: String,
    frameworks: HashSet<String>,
}

impl SdkManifest {
    /// The manifest from its text.
    ///
    /// # Errors
    ///
    /// A text that says what is wrong, when the text is not an SDK manifest.
    pub fn parse(text: &str) -> Result<Self, String> {
        let value: serde_json::Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
        let generation = value.get("generation").and_then(serde_json::Value::as_str).ok_or("it has no text `generation`")?;
        let frameworks = texts(Some(value.get("frameworks").ok_or("it has no list `frameworks`")?), "frameworks", "the manifest")?;
        Ok(SdkManifest { generation: generation.to_string(), frameworks: frameworks.into_iter().collect() })
    }

    /// The frameworks that `code` names, as One's plugin finds them: each match of
    /// `["'`]([A-Za-z_][A-Za-z0-9_]*)_([a-f0-9]{16})["'`]` whose hex part is the generation and whose name is a
    /// framework of the manifest.
    #[must_use]
    pub fn frameworks_in(&self, code: &str) -> BTreeSet<String> {
        let bytes = code.as_bytes();
        let quote = |b: u8| matches!(b, b'"' | b'\'' | b'`');
        let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
        let mut found = BTreeSet::new();
        let mut at = 0;
        while at < bytes.len() {
            if !quote(bytes[at]) {
                at += 1;
                continue;
            }
            let start = at + 1;
            let mut end = start;
            while end < bytes.len() && word(bytes[end]) {
                end += 1;
            }
            // The run of word characters must end at a quote, start with a letter or `_`, and be `<name>_<16 hex>`.
            let run = &code[start..end];
            let matched = end < bytes.len()
                && quote(bytes[end])
                && run.len() >= 18
                && (run.as_bytes()[0].is_ascii_alphabetic() || run.as_bytes()[0] == b'_')
                && run.as_bytes()[run.len() - 17] == b'_'
                && run[run.len() - 16..].bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
            if matched {
                let (name, generation) = (&run[..run.len() - 17], &run[run.len() - 16..]);
                if generation == self.generation && self.frameworks.contains(name) {
                    found.insert(name.to_string());
                }
                at = end + 1;
            } else {
                at += 1;
            }
        }
        found
    }
}

/// The link set of a bundle, or of a binary: the groups and the SDK frameworks, each sorted, each once.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IosLinkSet {
    /// The feature groups.
    pub groups: Vec<String>,
    /// The SDK framework modules.
    pub frameworks: Vec<String>,
}

impl IosLinkSet {
    /// A set of these groups and frameworks.
    pub fn new(groups: impl IntoIterator<Item = String>, frameworks: impl IntoIterator<Item = String>) -> Self {
        let sorted = |items: BTreeSet<String>| items.into_iter().collect();
        IosLinkSet { groups: sorted(groups.into_iter().collect()), frameworks: sorted(frameworks.into_iter().collect()) }
    }

    /// The line of the iOS fingerprint: `ios-link-set groups=[…] frameworks=[…]`, each list as JSON.
    #[must_use]
    pub fn fingerprint_line(&self) -> String {
        format!("ios-link-set {}", self.lists())
    }

    fn lists(&self) -> String {
        let list = |items: &[String]| serde_json::Value::from(items.to_vec()).to_string();
        format!("groups={} frameworks={}", list(&self.groups), list(&self.frameworks))
    }
}

/// What a binary links: the record of a binary (spec F18).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkedSet {
    /// Every group and every framework: a debug binary, whose pod compiles every group.
    All,
    /// The groups and frameworks of a release binary, from the `ios/one-link-set.json` that `pod install` read.
    Set(IosLinkSet),
}

impl LinkedSet {
    /// The JSON form of the record: `"all"`, or `{"groups": [...], "frameworks": [...]}`.
    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            LinkedSet::All => serde_json::Value::from("all"),
            LinkedSet::Set(set) => serde_json::json!({ "groups": set.groups, "frameworks": set.frameworks }),
        }
    }

    /// The record from its JSON form.
    ///
    /// # Errors
    ///
    /// A [`BuildError::IosLinkSetInvalid`] for another form.
    pub fn from_json(value: &serde_json::Value) -> Result<Self, BuildError> {
        if value.as_str() == Some("all") {
            return Ok(LinkedSet::All);
        }
        let set: IosLinkSet = serde_json::from_value(value.clone()).map_err(|error| BuildError::IosLinkSetInvalid {
            file: "the link-set record".into(),
            reason: format!("is not \"all\" or {{\"groups\": [...], \"frameworks\": [...]}}: {error}"),
        })?;
        Ok(LinkedSet::Set(IosLinkSet::new(set.groups, set.frameworks)))
    }
}

/// Refuses an update whose link set has a group or a framework that the binary's record does not hold.
///
/// # Errors
///
/// A [`BuildError::IosGroupNotLinked`] that names what is missing and what the record holds.
pub fn check_linked(linked: &LinkedSet, update: &IosLinkSet) -> Result<(), BuildError> {
    let LinkedSet::Set(record) = linked else { return Ok(()) };
    let missing = |used: &[String], held: &[String]| used.iter().filter(|item| !held.contains(item)).cloned().collect::<Vec<_>>();
    let groups = missing(&update.groups, &record.groups);
    let frameworks = missing(&update.frameworks, &record.frameworks);
    if groups.is_empty() && frameworks.is_empty() {
        return Ok(());
    }
    let mut uses = Vec::new();
    if !groups.is_empty() {
        uses.push(format!("the groups {}", groups.join(", ")));
    }
    if !frameworks.is_empty() {
        uses.push(format!("the SDK frameworks {}", frameworks.join(", ")));
    }
    let list = |items: &[String], none: &str| if items.is_empty() { none.to_string() } else { items.join(", ") };
    let linked = format!("the groups {} and the SDK frameworks {}", list(&record.groups, "(none)"), list(&record.frameworks, "(none)"));
    Err(BuildError::IosGroupNotLinked { uses: uses.join(" and "), linked })
}

/// The link set of the app's release binary: its `ios/one-link-set.json`, by the rule of One's pod (each group must be
/// in the catalog). `frameworks` is optional (One writes the file without it when its bundler gave no report).
///
/// # Errors
///
/// [`BuildError::IosLinkSetMissing`] when the file does not exist; [`BuildError::IosLinkSetInvalid`] when it cannot be
/// read, has no list of texts `groups`, or names a group that the catalog does not have.
pub(crate) fn binary_link_set(app: &Path, catalog: &LinkCatalog) -> Result<IosLinkSet, BuildError> {
    let path = app.join(LINK_SET_FILE);
    if std::fs::symlink_metadata(&path).is_err() {
        return Err(BuildError::IosLinkSetMissing);
    }
    let invalid = |reason: String| BuildError::IosLinkSetInvalid { file: LINK_SET_FILE.into(), reason };
    let text = std::fs::read_to_string(&path).map_err(|error| invalid(format!("cannot be read: {error}")))?;
    let value: serde_json::Value = serde_json::from_str(&text).map_err(|error| invalid(format!("is not valid JSON: {error}")))?;
    let form = "(`one prebuild --platform ios` writes {\"groups\": [...], \"frameworks\": [...]})";
    let groups = value.get("groups").ok_or_else(|| invalid(format!("has no list `groups` {form}")))?;
    let groups = texts(Some(groups), "groups", "the file").map_err(|reason| invalid(format!("{reason} {form}")))?;
    let frameworks = texts(value.get("frameworks"), "frameworks", "the file").map_err(|reason| invalid(format!("{reason} {form}")))?;
    if let Some(unknown) = groups.iter().find(|group| !catalog.has_group(group)) {
        return Err(invalid(format!("names the group {unknown}, which One's catalog does not have")));
    }
    Ok(IosLinkSet::new(groups, frameworks))
}

/// The app's `ios/one-link-set.json` by the rule of One's pod: the set that `ferrobase fingerprint` reads for a release
/// binary.
///
/// # Errors
///
/// [`BuildError::IosLinkSetMissing`] when the file does not exist; [`BuildError::IosLinkSetInvalid`] when it cannot be
/// read, has another form, or names a group that `catalog` does not have.
pub fn app_ios_link_set(app: &Path, catalog: &LinkCatalog) -> Result<IosLinkSet, BuildError> {
    binary_link_set(app, catalog)
}

/// The catalog of groups of the One that the app finds; `None` when the app has no One, or its One has no catalog.
///
/// # Errors
///
/// A [`BuildError::IosLinkSetInvalid`] when the catalog or One's SDK manifest cannot be read or has another form.
pub fn app_link_catalog(app: &Path) -> Result<Option<LinkCatalog>, BuildError> {
    Ok(OneLinkFiles::of_app(app)?.map(|files| LinkCatalog::clone(&files.catalog)))
}

/// What a Release pod of One compiled, read from the build settings that CocoaPods wrote at `pod install` (One's
/// `compiledGroups` and `assertLinkSet`): the groups of `catalog` whose flag `ONE_GROUP_<GROUP>` is on the line
/// `SWIFT_ACTIVE_COMPILATION_CONDITIONS =` of `one_xcconfig` (`One.release.xcconfig`), and the frameworks of the line
/// `ONE_IOS_SDK_FRAMEWORKS =` of `sdk_xcconfig` (`OneSDKBindings.release.xcconfig`; none when there is no such file).
#[must_use]
pub fn compiled_link_set(catalog: &LinkCatalog, one_xcconfig: &str, sdk_xcconfig: Option<&str>) -> IosLinkSet {
    let line = one_xcconfig.split('\n').find(|line| line.starts_with("SWIFT_ACTIVE_COMPILATION_CONDITIONS =")).unwrap_or("");
    let is_flag_char = |c: char| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_';
    // One's `line.match(/ONE_GROUP_[A-Z0-9_]+/g)`: each match runs to the first character that is not [A-Z0-9_].
    let mut flags = BTreeSet::new();
    let mut rest = line;
    while let Some(at) = rest.find("ONE_GROUP_") {
        let tail = &rest[at + "ONE_GROUP_".len()..];
        let end = tail.find(|c: char| !is_flag_char(c)).unwrap_or(tail.len());
        if end > 0 {
            flags.insert(format!("ONE_GROUP_{}", &tail[..end]));
        }
        rest = &tail[end..];
    }
    let groups = catalog.groups().iter().filter(|group| flags.contains(&format!("ONE_GROUP_{}", group.to_uppercase()))).cloned();
    let frameworks = sdk_xcconfig
        .and_then(|text| text.lines().find_map(|line| line.strip_prefix("ONE_IOS_SDK_FRAMEWORKS =")))
        .map(|list| list.split_whitespace().map(String::from).collect::<Vec<_>>())
        .unwrap_or_default();
    IosLinkSet::new(groups.collect::<Vec<_>>(), frameworks)
}

/// The files of One that the analysis reads, for the app's One (One's `readCatalog` and its SDK manifest).
#[derive(Debug, Clone)]
pub(crate) struct OneLinkFiles {
    pub(crate) catalog: Arc<LinkCatalog>,
    pub(crate) sdk: Arc<SdkManifest>,
    /// The directory of One's package and its real path: One's sources are not the app's use of One.
    pub(crate) own: Vec<PathBuf>,
    /// One's member rewrite, against One's `dist/esm/one-shared.native.js` (by the real path, as One's plugin names it).
    pub(crate) members: Arc<OneMembers>,
}

impl OneLinkFiles {
    /// The files of the One package that the app finds, or none when the app has no One or its One has no catalog
    /// (then One's pod has no groups to leave out).
    ///
    /// # Errors
    ///
    /// A [`BuildError::IosLinkSetInvalid`] when the catalog or the SDK manifest cannot be read or has another form.
    pub(crate) fn of_app(app: &Path) -> Result<Option<Self>, BuildError> {
        let Some(dir) = app.ancestors().map(|dir| dir.join("node_modules/one")).find(|dir| dir.is_dir()) else { return Ok(None) };
        let file = dir.join(CATALOG_FILE);
        if !file.is_file() {
            return Ok(None);
        }
        let invalid = |file: &Path, reason: String| BuildError::IosLinkSetInvalid { file: display(app, file), reason };
        let read = |file: &Path| std::fs::read_to_string(file).map_err(|error| invalid(file, format!("cannot be read: {error}")));
        let catalog =
            LinkCatalog::parse(&read(&file)?).map_err(|error| invalid(&file, format!("is not One's catalog of groups: {error}")))?;
        let sdk_file = dir.join(SDK_FILE);
        let sdk =
            SdkManifest::parse(&read(&sdk_file)?).map_err(|error| invalid(&sdk_file, format!("is not One's SDK manifest: {error}")))?;
        let mut own = vec![dir.clone()];
        own.extend(dir.canonicalize().ok().filter(|real| *real != dir));
        let real = own.last().cloned().unwrap_or_else(|| dir.clone());
        let members = Arc::new(OneMembers::new(&real.join("dist/esm/one-shared.native.js")));
        Ok(Some(OneLinkFiles { catalog: Arc::new(catalog), sdk: Arc::new(sdk), own, members }))
    }
}

/// The analysis and the member rewrite of the modules of one iOS bundle run, as One's plugin does them.
#[derive(Debug)]
pub(crate) struct LinkScan {
    files: OneLinkFiles,
    usage: Mutex<LinkUsage>,
    dom: Mutex<bool>,
    /// The reads of One that the rewrite left in place: One's object stays in the bundle.
    escapes: Mutex<Vec<String>>,
    /// The SDK frameworks by One's rule ([`LinkScan::bundle`]), once the bundle is generated.
    frameworks: Mutex<Option<BTreeSet<String>>>,
    /// The modules that the rewrite imports.
    imports: Mutex<HashSet<String>>,
}

impl LinkScan {
    pub(crate) fn new(files: OneLinkFiles) -> Self {
        LinkScan {
            files,
            usage: Mutex::default(),
            dom: Mutex::default(),
            escapes: Mutex::default(),
            frameworks: Mutex::default(),
            imports: Mutex::default(),
        }
    }

    /// Reads the source of the module `id` (as it is on disk, before any transform, as One's plugin does), and gives
    /// the module that One's member rewrite makes of it, when the rewrite changes it.
    pub(crate) fn module(&self, id: &str, code: &str) -> Option<String> {
        let file = id.split('?').next().unwrap_or(id);
        if file.starts_with('\0') || file.starts_with("virtual:") {
            return None;
        }
        if is_dom_component(code, file) {
            *self.dom.lock().unwrap_or_else(PoisonError::into_inner) = true;
        }
        if self.files.own.iter().any(|dir| Path::new(file).starts_with(dir)) {
            return None;
        }
        if self.files.catalog.might_use_groups(code) {
            let mut usage = LinkUsage::default();
            let members = &self.files.members;
            self.files.catalog.analyze_module(code, file, &|path| members.resolves(path), &mut usage);
            self.usage.lock().unwrap_or_else(PoisonError::into_inner).merge(usage);
        }
        // One's test before the rewrite: `/["'`]one["'`]/`.
        if !["'one'", "\"one\"", "`one`", "'one\"", "'one`", "\"one'", "\"one`", "`one'", "`one\""].iter().any(|q| code.contains(q)) {
            return None;
        }
        let rewritten = self.files.members.rewrite(code, file);
        // The patch of One: a read of One that the member rewrite cannot follow counts every group, so the two
        // analyses never disagree in the unsafe direction.
        if !rewritten.escapes.is_empty() {
            self.usage.lock().unwrap_or_else(PoisonError::into_inner).all = true;
        }
        self.escapes.lock().unwrap_or_else(PoisonError::into_inner).extend(rewritten.escapes);
        self.imports.lock().unwrap_or_else(PoisonError::into_inner).extend(rewritten.imports);
        rewritten.code
    }

    /// Whether `specifier` is an import that the member rewrite wrote: an absolute path of a file of One. The read rule
    /// of app code does not apply to it (the build wrote it, not the app).
    pub(crate) fn is_rewrite_import(&self, specifier: &str) -> bool {
        self.imports.lock().unwrap_or_else(PoisonError::into_inner).contains(specifier)
    }

    /// One's rule for the SDK frameworks (`generateBundle`): the framework modules that the output chunk names. When the
    /// rewrite left no read of One in place and only One's entry imports One's object, only those of the modules that
    /// the bundle reaches without One's object count.
    pub(crate) fn bundle(&self, ctx: &PluginContext, chunk: &str) {
        let sdk = &self.files.sdk;
        let in_bundle = sdk.frameworks_in(chunk);
        let dist: Vec<PathBuf> = self.files.own.iter().map(|dir| dir.join("dist/esm")).collect();
        let named = |names: &[&str]| -> Vec<String> {
            dist.iter().flat_map(|dir| names.iter().map(move |name| dir.join(name).display().to_string())).collect()
        };
        let one_object = named(&["one.native.js", "one-shared.native.js"]);
        let entries = named(&["index.native.js"]);
        let escaped = !self.escapes.lock().unwrap_or_else(PoisonError::into_inner).is_empty();
        let imported_elsewhere = one_object.iter().any(|id| {
            ctx.get_module_info(id).is_some_and(|info| {
                info.importers
                    .iter()
                    .any(|importer| !one_object.iter().any(|o| o == importer.as_str()) && !entries.iter().any(|e| e == importer.as_str()))
            })
        });
        let frameworks = if escaped || imported_elsewhere {
            in_bundle
        } else {
            let mut seen: Vec<String> = ctx
                .get_module_ids()
                .iter()
                .filter(|id| ctx.get_module_info(id).is_some_and(|info| info.is_entry))
                .map(ToString::to_string)
                .collect();
            let mut found = BTreeSet::new();
            let mut at = 0;
            while let Some(id) = seen.get(at).cloned() {
                at += 1;
                let Some(info) = ctx.get_module_info(&id) else { continue };
                if let Some(code) = &info.code {
                    found.extend(sdk.frameworks_in(code));
                }
                for next in info.imported_ids.iter().chain(&info.dynamically_imported_ids) {
                    let next = next.as_str();
                    if !one_object.iter().any(|o| o == next) && !seen.iter().any(|s| s == next) {
                        seen.push(next.to_string());
                    }
                }
            }
            found.retain(|name| in_bundle.contains(name));
            found
        };
        *self.frameworks.lock().unwrap_or_else(PoisonError::into_inner) = Some(frameworks);
    }

    /// The link set of the bundle whose final code is `code`.
    pub(crate) fn finish(&self, code: &str) -> IosLinkSet {
        let usage = std::mem::take(&mut *self.usage.lock().unwrap_or_else(PoisonError::into_inner));
        let mut groups = self.files.catalog.groups_for_usage(&usage);
        if *self.dom.lock().unwrap_or_else(PoisonError::into_inner) {
            groups.push(WEB_GROUP.to_string());
        }
        let frameworks = self.frameworks.lock().unwrap_or_else(PoisonError::into_inner).take();
        IosLinkSet::new(groups, frameworks.unwrap_or_else(|| self.files.sdk.frameworks_in(code)))
    }
}

/// Whether `byte` is a byte of a word, as JavaScript's `[\w$]` without the `u` flag.
fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$'
}

/// Each whole word of `code`: a longest run of `[A-Za-z0-9_$]`. A key is found here exactly where One's
/// `(?<![\w$])key(?![\w$])` finds it (the keys of the catalog are such words).
fn words(code: &str) -> impl Iterator<Item = &str> {
    let bytes = code.as_bytes();
    let mut at = 0;
    std::iter::from_fn(move || {
        while at < bytes.len() && !is_word_byte(bytes[at]) {
            at += 1;
        }
        if at == bytes.len() {
            return None;
        }
        let start = at;
        while at < bytes.len() && is_word_byte(bytes[at]) {
            at += 1;
        }
        // The run is of ASCII bytes, so both ends are character boundaries.
        code.get(start..at)
    })
}

/// Whether `code` names a `one` entry point: One's `/['"]one(?:\/[^'"]*)?['"]/`, with the backtick of the patch
/// (`` require(`one`) ``).
fn names_one_entry(code: &str) -> bool {
    let bytes = code.as_bytes();
    let quote = |b: u8| b == b'\'' || b == b'"' || b == b'`';
    code.match_indices("one").any(|(at, _)| {
        let before = at.checked_sub(1).and_then(|i| bytes.get(i)).copied();
        match (before, bytes.get(at + 3).copied()) {
            (Some(b), Some(after)) if quote(b) && quote(after) => true,
            (Some(b), Some(b'/')) if quote(b) => bytes[at + 4..].iter().any(|&c| quote(c)),
            _ => false,
        }
    })
}

/// Whether a module specifier is a `one` entry point: One's `/^one(?:\/.*)?$/` (`.` is no line terminator).
fn one_source(specifier: &str) -> bool {
    specifier == "one" || specifier.strip_prefix("one/").is_some_and(|rest| !rest.contains(['\n', '\r', '\u{2028}', '\u{2029}']))
}

fn literal_text(literal: &StringLiteral<'_>) -> String {
    literal.value.as_str().map_or_else(|| literal.value.display().to_string(), String::from)
}

/// What a binding holds (One's `Held`): the exports of a `one` entry point, the `One` object, or a platform namespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Held {
    Module,
    One,
    Platform,
}

/// The move that one read makes (One's `step`).
fn step(held: Held, name: &str) -> Option<Held> {
    match (held, name) {
        (Held::Module, "One") => Some(Held::One),
        (Held::One, "iOS" | "UI" | "Android") => Some(Held::Platform),
        _ => None,
    }
}

/// The expression inside parentheses and the TypeScript wrappers (One's `unwrap`, less the chain, which
/// [`held_by`] takes apart).
fn unwrap<'b, 'a>(mut expression: &'b Expression<'a>) -> &'b Expression<'a> {
    loop {
        expression = match expression {
            Expression::ParenthesizedExpression(e) => &e.expression,
            Expression::TSAsExpression(e) => &e.expression,
            Expression::TSSatisfiesExpression(e) => &e.expression,
            Expression::TSNonNullExpression(e) => &e.expression,
            Expression::TSTypeAssertion(e) => &e.expression,
            _ => return expression,
        };
    }
}

/// The name that a computed member reads, when it is static (One's `staticName`): a string or a template with no value.
fn static_name(expression: &Expression<'_>) -> Option<String> {
    match expression {
        Expression::StringLiteral(literal) => Some(literal_text(literal)),
        Expression::TemplateLiteral(template) if template.expressions.is_empty() => {
            template.quasis.first().and_then(|q| q.value.cooked).map(|c| c.as_str().map_or_else(|| c.display().to_string(), String::from))
        }
        _ => None,
    }
}

/// The source of an `import(...)` names a `one` entry point.
fn imports_one(import: &ImportExpression<'_>) -> bool {
    matches!(&import.source, Expression::StringLiteral(s) if one_source(&literal_text(s)))
}

/// What an expression holds (One's `heldBy`).
fn held_by(bindings: &HashMap<String, Held>, expression: &Expression<'_>) -> Option<Held> {
    match unwrap(expression) {
        Expression::Identifier(id) => bindings.get(id.name.as_str()).copied(),
        Expression::ChainExpression(chain) => held_by_chain(bindings, &chain.expression),
        Expression::AwaitExpression(e) => match &e.argument {
            Expression::ImportExpression(import) if imports_one(import) => Some(Held::Module),
            _ => None,
        },
        Expression::CallExpression(call) => held_by_call(call),
        e => e.as_member_expression().and_then(|member| held_by_member(bindings, member)),
    }
}

fn held_by_chain(bindings: &HashMap<String, Held>, element: &ChainElement<'_>) -> Option<Held> {
    match element {
        ChainElement::CallExpression(call) => held_by_call(call),
        ChainElement::TSNonNullExpression(e) => held_by(bindings, &e.expression),
        e => e.as_member_expression().and_then(|member| held_by_member(bindings, member)),
    }
}

fn held_by_member(bindings: &HashMap<String, Held>, member: &MemberExpression<'_>) -> Option<Held> {
    let (object, name) = member_parts(member);
    step(held_by(bindings, object)?, &name?)
}

/// The object of a member read and the name that it reads, when the name is static.
fn member_parts<'b, 'a>(member: &'b MemberExpression<'a>) -> (&'b Expression<'a>, Option<String>) {
    match member {
        MemberExpression::StaticMemberExpression(m) => (&m.object, Some(m.property.name.to_string())),
        MemberExpression::ComputedMemberExpression(m) => (&m.object, static_name(&m.expression)),
        MemberExpression::PrivateFieldExpression(m) => (&m.object, Some(m.field.name.to_string())),
    }
}

/// `require('one')` (also `require('one/…')`) holds the module.
fn held_by_call(call: &CallExpression<'_>) -> Option<Held> {
    let callee = matches!(unwrap(&call.callee), Expression::Identifier(id) if id.name == "require");
    let one = matches!(call.arguments.as_slice(), [Argument::StringLiteral(s)] if one_source(&literal_text(s)));
    (callee && one).then_some(Held::Module)
}

/// The name of a non-computed property key (One: an `Identifier` key, or a `Literal` key as a text). Only names that
/// can be keys of the catalog matter, so a number keeps its source text.
fn key_name(key: &PropertyKey<'_>) -> Option<String> {
    match key {
        PropertyKey::StaticIdentifier(id) => Some(id.name.to_string()),
        PropertyKey::StringLiteral(s) => Some(literal_text(s)),
        PropertyKey::NumericLiteral(n) => Some(n.value.to_string()),
        _ => None,
    }
}

/// The name of a property in a destructuring pattern (One's `bindPattern`): a non-computed identifier, or any literal
/// (also a computed one); none for a computed expression.
fn pattern_name(key: &PropertyKey<'_>, computed: bool) -> Option<String> {
    match key {
        PropertyKey::StaticIdentifier(id) if !computed => Some(id.name.to_string()),
        PropertyKey::StringLiteral(s) => Some(literal_text(s)),
        PropertyKey::NumericLiteral(n) => Some(n.value.to_string()),
        PropertyKey::BooleanLiteral(b) => Some(b.value.to_string()),
        PropertyKey::NullLiteral(_) => Some("null".into()),
        PropertyKey::BigIntLiteral(b) => Some(b.value.to_string()),
        PropertyKey::RegExpLiteral(r) => Some(r.raw.map(|raw| raw.to_string()).unwrap_or_default()),
        _ => None,
    }
}

fn export_name(name: &ModuleExportName<'_>) -> String {
    match name {
        ModuleExportName::IdentifierName(n) => n.name.to_string(),
        ModuleExportName::IdentifierReference(n) => n.name.to_string(),
        ModuleExportName::StringLiteral(s) => literal_text(s),
    }
}

/// The first pass (One's `collect`): the `one` imports and re-exports, and each alias site.
#[derive(Default)]
struct Collect<'a> {
    imports: Vec<&'a ImportDeclaration<'a>>,
    named: Vec<&'a ExportFromDeclaration<'a>>,
    stars: Vec<&'a ExportAllDeclaration<'a>>,
    declarators: Vec<&'a VariableDeclarator<'a>>,
    assignments: Vec<&'a AssignmentExpression<'a>>,
    /// The names that an exported variable declaration binds, also in a namespace (the patch of One).
    exported: Vec<String>,
}

impl<'a> Visit<'a> for Collect<'a> {
    fn enter_node(&mut self, kind: AstKind<'a>) {
        match kind {
            AstKind::ImportDeclaration(it) => self.imports.push(it),
            AstKind::ExportFromDeclaration(it) => self.named.push(it),
            AstKind::ExportAllDeclaration(it) => self.stars.push(it),
            AstKind::ExportDeclaration(it) => {
                if let Declaration::VariableDeclaration(declaration) = &it.declaration {
                    for declarator in &declaration.declarations {
                        self.exported.extend(declarator.id.get_binding_identifiers().iter().map(|id| id.name.to_string()));
                    }
                }
            }
            AstKind::VariableDeclarator(it) if it.init.is_some() => self.declarators.push(it),
            AstKind::AssignmentExpression(it) if it.operator == AssignmentOperator::Assign => self.assignments.push(it),
            _ => {}
        }
    }

    // Types hold no value (One visits no TypeScript node but those of `valueTs`).
    fn visit_ts_type(&mut self, _it: &TSType<'a>) {}
}

/// Where an expression stands (One's `safeParent`): a place that only reads it or makes an alias of it, the argument
/// of `await` (where `import('one')` is followed), or any other place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Parent {
    Other,
    Safe,
    Await,
}

/// The second pass (One's `visit`).
struct Analysis<'c, 'u> {
    keys: &'c HashMap<String, Vec<String>>,
    /// The names of the catalog, and whether One's object resolves a path (the member table of One's member rewrite):
    /// a static read of another name (not a step into a namespace) is `all` (the patch).
    names: &'c HashMap<String, Vec<String>>,
    resolves: &'c dyn Fn(&[String]) -> bool,
    bindings: HashMap<String, Held>,
    usage: &'u mut LinkUsage,
}

impl Analysis<'_, '_> {
    /// The bindings of the first pass, then the aliases until none is left to find (a use can come before its
    /// declaration).
    fn collect(&mut self, found: &Collect<'_>) {
        for import in &found.imports {
            if !one_source(&literal_text(&import.source)) {
                continue;
            }
            for specifier in import.specifiers.iter().flatten() {
                match specifier {
                    ImportDeclarationSpecifier::ImportNamespaceSpecifier(s) => {
                        self.bindings.insert(s.local.name.to_string(), Held::Module);
                    }
                    ImportDeclarationSpecifier::ImportDefaultSpecifier(s) => {
                        self.bindings.insert(s.local.name.to_string(), Held::One);
                    }
                    ImportDeclarationSpecifier::ImportSpecifier(s) => {
                        let imported = export_name(&s.imported);
                        if imported == "One" {
                            self.bindings.insert(s.local.name.to_string(), Held::One);
                        } else {
                            self.usage.names.insert(imported);
                        }
                    }
                }
            }
        }
        for export in &found.named {
            if !one_source(&literal_text(&export.source)) {
                continue;
            }
            for specifier in &export.specifiers {
                let local = export_name(&specifier.local);
                // The patch of One: `export { One } from 'one'` (or its default) hands the namespace to whoever imports
                // this module.
                let value = !export.export_kind.is_type() && !specifier.export_kind.is_type();
                if value && (local == "One" || local == "default") {
                    self.all();
                }
                self.usage.names.insert(local);
            }
        }
        if found.stars.iter().any(|export| one_source(&literal_text(&export.source))) {
            self.usage.all = true;
        }
        let mut size = usize::MAX;
        while size != self.bindings.len() {
            size = self.bindings.len();
            for declarator in &found.declarators {
                let Some(held) = declarator.init.as_ref().and_then(|init| held_by(&self.bindings, init)) else { continue };
                self.bind_binding(&declarator.id, held, false);
            }
            for assignment in &found.assignments {
                let Some(held) = held_by(&self.bindings, &assignment.right) else { continue };
                self.bind_target(&assignment.left, held, false);
            }
        }
        // The patch of One: an alias that the module exports hands the namespace to whoever imports this module.
        if found.exported.iter().any(|name| self.bindings.contains_key(name)) {
            self.all();
        }
    }

    fn all(&mut self) {
        self.usage.all = true;
    }

    fn key(&mut self, name: &str) {
        if self.keys.contains_key(name) {
            self.usage.keys.insert(name.to_string());
        }
    }

    /// The property of a destructuring pattern against something that holds a namespace (One's `bindPattern`, the
    /// `ObjectPattern` arm). Gives the namespace that the property's value holds.
    fn bind_property(&mut self, key: &PropertyKey<'_>, computed: bool, held: Held, record: bool) -> Option<Held> {
        let Some(name) = pattern_name(key, computed) else {
            if record {
                self.all();
            }
            return None;
        };
        let next = step(held, &name);
        if record {
            self.usage.names.insert(name);
        }
        next
    }

    /// One's `bindPattern` on a declaration pattern.
    fn bind_binding(&mut self, pattern: &BindingPattern<'_>, held: Held, record: bool) {
        match pattern {
            BindingPattern::BindingIdentifier(id) => {
                self.bindings.insert(id.name.to_string(), held);
            }
            BindingPattern::AssignmentPattern(p) => self.bind_binding(&p.left, held, record),
            BindingPattern::ObjectPattern(object) => {
                for property in &object.properties {
                    if let Some(next) = self.bind_property(&property.key, property.computed, held, record) {
                        self.bind_binding(&property.value, next, record);
                    }
                }
                if let Some(rest) = &object.rest {
                    self.bind_binding(&rest.argument, held, record);
                }
            }
            BindingPattern::ArrayPattern(_) => {
                if record {
                    self.all();
                }
            }
        }
    }

    /// One's `bindPattern` on an assignment target.
    fn bind_target(&mut self, target: &AssignmentTarget<'_>, held: Held, record: bool) {
        match target {
            AssignmentTarget::AssignmentTargetIdentifier(id) => {
                self.bindings.insert(id.name.to_string(), held);
            }
            AssignmentTarget::ObjectAssignmentTarget(object) => {
                for property in &object.properties {
                    match property {
                        AssignmentTargetProperty::AssignmentTargetPropertyIdentifier(p) => {
                            let name = p.binding.name.to_string();
                            let next = step(held, &name);
                            if record {
                                self.usage.names.insert(name);
                            }
                            // `{ a }` and `{ a = 1 }`: the value is the identifier, in an assignment pattern or not.
                            if let Some(next) = next {
                                self.bindings.insert(p.binding.name.to_string(), next);
                            }
                        }
                        AssignmentTargetProperty::AssignmentTargetPropertyProperty(p) => {
                            if let Some(next) = self.bind_property(&p.name, p.computed, held, record) {
                                self.bind_maybe_default(&p.binding, next, record);
                            }
                        }
                    }
                }
                if let Some(rest) = &object.rest {
                    self.bind_target(&rest.target, held, record);
                }
            }
            _ => {
                if record {
                    self.all();
                }
            }
        }
    }

    fn bind_maybe_default(&mut self, target: &AssignmentTargetMaybeDefault<'_>, held: Held, record: bool) {
        match target {
            AssignmentTargetMaybeDefault::AssignmentTargetWithDefault(t) => self.bind_target(&t.binding, held, record),
            other => {
                if let Some(target) = other.as_assignment_target() {
                    self.bind_target(target, held, record);
                }
            }
        }
    }

    /// An identifier that the generic walk reaches (One's `Identifier` case).
    fn identifier(&mut self, name: &str, parent: Parent) {
        if parent == Parent::Other && self.bindings.contains_key(name) {
            self.all();
        }
        // The patch of One: `require` that is not a direct call of the global name (`call` does not come here for the
        // callee of a direct call).
        if name == "require" {
            self.all();
        }
    }

    /// Whether a static read of `name` off what `held` holds is safe (the patch of One: `allowed`): a step into a
    /// namespace, a name of the catalog, or a member that One's object resolves (`One.Updates`; off a platform
    /// namespace, a member of any of the three).
    fn allowed(&self, held: Held, name: &str) -> bool {
        let path = |first: &str| vec![first.to_string(), name.to_string()];
        step(held, name).is_some()
            || self.names.contains_key(name)
            || (held == Held::One && (self.resolves)(&[name.to_string()]))
            || (held == Held::Platform && ["iOS", "UI", "Android"].iter().any(|platform| (self.resolves)(&path(platform))))
    }

    /// A member read (One's `MemberExpression` case, before the walk). The patch of One: a static read is safe only
    /// when it is [`Analysis::allowed`], and a member `require` is `all`.
    fn member(&mut self, object: &Expression<'_>, name: Option<String>) {
        if let Some(held) = held_by(&self.bindings, object) {
            match name.as_deref() {
                Some(read) if !self.allowed(held, read) => self.all(),
                Some(read) => {
                    self.usage.names.insert(read.to_string());
                }
                None => self.all(),
            }
        }
        if name.as_deref() == Some("require") {
            self.all();
        }
    }
}

impl<'a> Analysis<'_, '_> {
    /// An assignment; `statement`: it is the whole expression of an expression statement. The patch of One: an
    /// assignment of a namespace is an alias only as a whole statement; as a value (`(a = One)`, `b = a = One`) it
    /// hands the namespace on.
    fn assignment(&mut self, it: &AssignmentExpression<'a>, statement: bool) {
        let held = held_by(&self.bindings, &it.right);
        if held.is_some() && !statement {
            self.all();
        }
        let assign = it.operator == AssignmentOperator::Assign;
        let pattern = !matches!(it.left, AssignmentTarget::AssignmentTargetIdentifier(_)) && it.left.as_member_expression().is_none();
        match held {
            Some(held) if assign && pattern => self.bind_target(&it.left, held, true),
            _ => self.pattern_target(&it.left),
        }
        let parent = if assign && target_is_identifier(&it.left) { Parent::Safe } else { Parent::Other };
        self.expression(&it.right, parent);
    }

    /// The property case of One (`Property`, `PropertyDefinition`, `MethodDefinition`): a non-computed name is a key;
    /// a computed key is read.
    fn property_key(&mut self, key: &PropertyKey<'a>, computed: bool) {
        if computed {
            if let Some(expression) = key.as_expression() {
                self.visit_expression(expression);
            }
        } else if let Some(name) = key_name(key) {
            self.key(&name);
        }
    }

    /// An expression in a place: `parent` is [`Parent::Other`] for each place that the generic walk reaches.
    fn expression(&mut self, expression: &Expression<'a>, parent: Parent) {
        // The patch of One: a namespace that a member, a wrapper or `await` gives, in a place that neither reads it nor
        // makes an alias of it, is handed elsewhere (`use(One.iOS)`, `{ ...One.iOS }`), as an identifier or a call is.
        let hands_on = matches!(
            expression,
            Expression::StaticMemberExpression(_)
                | Expression::ComputedMemberExpression(_)
                | Expression::PrivateFieldExpression(_)
                | Expression::ChainExpression(_)
                | Expression::ParenthesizedExpression(_)
                | Expression::TSAsExpression(_)
                | Expression::TSSatisfiesExpression(_)
                | Expression::TSNonNullExpression(_)
                | Expression::TSTypeAssertion(_)
                | Expression::AwaitExpression(_)
        );
        if hands_on && parent == Parent::Other && held_by(&self.bindings, expression).is_some() {
            self.all();
        }
        match expression {
            Expression::Identifier(id) => self.identifier(&id.name, parent),
            Expression::CallExpression(call) => self.call(call, parent),
            Expression::ImportExpression(import) => self.import(import, parent),
            other => walk::walk_expression(self, other),
        }
    }

    fn call(&mut self, call: &CallExpression<'a>, parent: Parent) {
        if parent == Parent::Other && held_by_call(call).is_some() {
            self.all();
        }
        // The patch of One: `` require(`one`) `` is the module, which `held_by` does not follow.
        let require = matches!(unwrap(&call.callee), Expression::Identifier(id) if id.name == "require");
        let template = matches!(call.arguments.as_slice(), [Argument::TemplateLiteral(t)]
            if t.expressions.is_empty() && t.quasis.first().and_then(|q| q.value.cooked).is_some_and(|c| one_source(&c.as_str().map_or_else(|| c.display().to_string(), String::from))));
        if require && template {
            self.all();
        }
        // The patch of One: a direct call of the global name `require` is the one safe use of `require` (each other
        // reaches `identifier`, which counts it as `all`).
        if matches!(&call.callee, Expression::Identifier(id) if id.name == "require") {
            for argument in &call.arguments {
                self.visit_argument(argument);
            }
        } else {
            walk::walk_call_expression(self, call);
        }
    }

    fn import(&mut self, import: &ImportExpression<'a>, parent: Parent) {
        if parent != Parent::Await && imports_one(import) {
            self.all();
        }
        walk::walk_import_expression(self, import);
    }

    /// One's `visitPattern` on a declaration pattern: a binding position holds no read, but a default value or a
    /// computed key can.
    fn pattern_binding(&mut self, pattern: &BindingPattern<'a>) {
        match pattern {
            BindingPattern::BindingIdentifier(_) => {}
            BindingPattern::AssignmentPattern(p) => {
                self.pattern_binding(&p.left);
                self.visit_expression(&p.right);
            }
            BindingPattern::ObjectPattern(object) => {
                for property in &object.properties {
                    self.pattern_property(&property.key, property.computed);
                    self.pattern_binding(&property.value);
                }
                if let Some(rest) = &object.rest {
                    self.pattern_binding(&rest.argument);
                }
            }
            BindingPattern::ArrayPattern(array) => {
                for element in array.elements.iter().flatten() {
                    self.pattern_binding(element);
                }
                if let Some(rest) = &array.rest {
                    self.pattern_binding(&rest.argument);
                }
            }
        }
    }

    /// The key of a property of a pattern: a computed key is read; an identifier key is a key of the catalog (a
    /// literal key is not, in One's `visitPattern`).
    fn pattern_property(&mut self, key: &PropertyKey<'a>, computed: bool) {
        if computed {
            if let Some(expression) = key.as_expression() {
                self.visit_expression(expression);
            }
        } else if let PropertyKey::StaticIdentifier(id) = key {
            self.key(&id.name);
        }
    }

    /// One's `visitPattern` on an assignment target.
    fn pattern_target(&mut self, target: &AssignmentTarget<'a>) {
        match target {
            AssignmentTarget::ObjectAssignmentTarget(object) => {
                for property in &object.properties {
                    match property {
                        AssignmentTargetProperty::AssignmentTargetPropertyIdentifier(p) => {
                            self.key(&p.binding.name);
                            if let Some(init) = &p.init {
                                self.visit_expression(init);
                            }
                        }
                        AssignmentTargetProperty::AssignmentTargetPropertyProperty(p) => {
                            self.pattern_property(&p.name, p.computed);
                            self.pattern_maybe_default(&p.binding);
                        }
                    }
                }
                if let Some(rest) = &object.rest {
                    self.pattern_target(&rest.target);
                }
            }
            AssignmentTarget::ArrayAssignmentTarget(array) => {
                for element in array.elements.iter().flatten() {
                    self.pattern_maybe_default(element);
                }
                if let Some(rest) = &array.rest {
                    self.pattern_target(&rest.target);
                }
            }
            // A member is read as at the top of a module (One: `visit(pattern, undefined, '')`).
            other => {
                if let Some(member) = other.as_member_expression() {
                    self.visit_member_expression(member);
                }
            }
        }
    }

    fn pattern_maybe_default(&mut self, target: &AssignmentTargetMaybeDefault<'a>) {
        match target {
            AssignmentTargetMaybeDefault::AssignmentTargetWithDefault(t) => {
                self.pattern_target(&t.binding);
                self.visit_expression(&t.init);
            }
            other => {
                if let Some(target) = other.as_assignment_target() {
                    self.pattern_target(target);
                }
            }
        }
    }
}

/// Whether an assignment target is an identifier, also inside TypeScript wrappers (One: `unwrap(left)`).
fn target_is_identifier(target: &AssignmentTarget<'_>) -> bool {
    let inner = match target {
        AssignmentTarget::AssignmentTargetIdentifier(_) => return true,
        AssignmentTarget::TSAsExpression(e) => &e.expression,
        AssignmentTarget::TSSatisfiesExpression(e) => &e.expression,
        AssignmentTarget::TSNonNullExpression(e) => &e.expression,
        AssignmentTarget::TSTypeAssertion(e) => &e.expression,
        _ => return false,
    };
    matches!(unwrap(inner), Expression::Identifier(_))
}

impl<'a> Visit<'a> for Analysis<'_, '_> {
    // Each expression that the generic walk reaches stands in a place that is not safe (One's `safeParent`); a safe place
    // calls `expression` with its own parent.
    fn visit_expression(&mut self, it: &Expression<'a>) {
        self.expression(it, Parent::Other);
    }

    // A member that is the target of an update or of a `for … in`/`of` hands the namespace on (One: its parent is not
    // safe). The target of an assignment is read by `pattern_target`, as One reads it.
    // A TypeScript wrapper there (`(One as any)++`) hands on what it holds in the same way.
    fn visit_simple_assignment_target(&mut self, it: &SimpleAssignmentTarget<'a>) {
        let held = match it {
            SimpleAssignmentTarget::TSAsExpression(e) => held_by(&self.bindings, &e.expression),
            SimpleAssignmentTarget::TSSatisfiesExpression(e) => held_by(&self.bindings, &e.expression),
            SimpleAssignmentTarget::TSNonNullExpression(e) => held_by(&self.bindings, &e.expression),
            SimpleAssignmentTarget::TSTypeAssertion(e) => held_by(&self.bindings, &e.expression),
            other => other.as_member_expression().and_then(|member| held_by_member(&self.bindings, member)),
        };
        if held.is_some() {
            self.all();
        }
        walk::walk_simple_assignment_target(self, it);
    }

    // The patch of One: `import O = require('one')`, and `import O = N.One` of a namespace, are aliases that the
    // analysis does not follow. The name that it declares is not read.
    fn visit_ts_import_equals_declaration(&mut self, it: &TSImportEqualsDeclaration<'a>) {
        let root = match &it.module_reference {
            TSModuleReference::ExternalModuleReference(reference) => {
                if one_source(&literal_text(&reference.expression)) {
                    self.all();
                }
                return;
            }
            TSModuleReference::IdentifierReference(id) => Some(id.name.as_str()),
            TSModuleReference::QualifiedName(name) => {
                let mut left = &name.left;
                loop {
                    match left {
                        TSTypeName::QualifiedName(inner) => left = &inner.left,
                        TSTypeName::IdentifierReference(id) => break Some(id.name.as_str()),
                        TSTypeName::ThisExpression(_) => break None,
                    }
                }
            }
        };
        if root.is_some_and(|name| self.bindings.contains_key(name)) {
            self.all();
        }
    }

    // Imports and re-exports were read by the first pass.
    fn visit_import_declaration(&mut self, _it: &ImportDeclaration<'a>) {}

    fn visit_export_all_declaration(&mut self, _it: &ExportAllDeclaration<'a>) {}

    fn visit_export_from_declaration(&mut self, _it: &ExportFromDeclaration<'a>) {}

    // `export { One }` hands the namespace to whoever imports this module.
    fn visit_export_specifier(&mut self, it: &ExportSpecifier<'a>) {
        if self.bindings.contains_key(&export_name(&it.local)) {
            self.all();
        }
    }

    fn visit_variable_declarator(&mut self, it: &VariableDeclarator<'a>) {
        let held = it.init.as_ref().and_then(|init| held_by(&self.bindings, init));
        match held {
            Some(held) if !matches!(it.id, BindingPattern::BindingIdentifier(_)) => self.bind_binding(&it.id, held, true),
            _ => self.pattern_binding(&it.id),
        }
        if let Some(init) = &it.init {
            self.expression(init, Parent::Safe);
        }
    }

    fn visit_assignment_expression(&mut self, it: &AssignmentExpression<'a>) {
        self.assignment(it, false);
    }

    fn visit_static_member_expression(&mut self, it: &StaticMemberExpression<'a>) {
        self.member(&it.object, Some(it.property.name.to_string()));
        self.expression(&it.object, Parent::Safe);
    }

    fn visit_computed_member_expression(&mut self, it: &ComputedMemberExpression<'a>) {
        self.member(&it.object, static_name(&it.expression));
        self.expression(&it.object, Parent::Safe);
        self.visit_expression(&it.expression);
    }

    fn visit_private_field_expression(&mut self, it: &PrivateFieldExpression<'a>) {
        self.member(&it.object, Some(it.field.name.to_string()));
        self.expression(&it.object, Parent::Safe);
    }

    fn visit_parenthesized_expression(&mut self, it: &ParenthesizedExpression<'a>) {
        self.expression(&it.expression, Parent::Safe);
    }

    fn visit_ts_as_expression(&mut self, it: &TSAsExpression<'a>) {
        self.expression(&it.expression, Parent::Safe);
    }

    fn visit_ts_satisfies_expression(&mut self, it: &TSSatisfiesExpression<'a>) {
        self.expression(&it.expression, Parent::Safe);
    }

    fn visit_ts_non_null_expression(&mut self, it: &TSNonNullExpression<'a>) {
        self.expression(&it.expression, Parent::Safe);
    }

    fn visit_ts_type_assertion(&mut self, it: &TSTypeAssertion<'a>) {
        self.expression(&it.expression, Parent::Safe);
    }

    // The patch of One: `await` is a safe place only for `import('one')`; `await One` hands the namespace on.
    fn visit_await_expression(&mut self, it: &AwaitExpression<'a>) {
        let parent = if matches!(it.argument, Expression::ImportExpression(_)) { Parent::Await } else { Parent::Other };
        self.expression(&it.argument, parent);
    }

    fn visit_chain_expression(&mut self, it: &ChainExpression<'a>) {
        match &it.expression {
            ChainElement::CallExpression(call) => self.call(call, Parent::Safe),
            ChainElement::TSNonNullExpression(e) => self.visit_ts_non_null_expression(e),
            other => {
                if let Some(member) = other.as_member_expression() {
                    self.visit_member_expression(member);
                }
            }
        }
    }

    fn visit_expression_statement(&mut self, it: &ExpressionStatement<'a>) {
        if let Expression::AssignmentExpression(assignment) = &it.expression {
            self.assignment(assignment, true);
        } else {
            self.expression(&it.expression, Parent::Safe);
        }
    }

    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        self.call(it, Parent::Other);
    }

    fn visit_import_expression(&mut self, it: &ImportExpression<'a>) {
        self.import(it, Parent::Other);
    }

    fn visit_identifier_reference(&mut self, it: &IdentifierReference<'a>) {
        self.identifier(&it.name, Parent::Other);
    }

    fn visit_binding_identifier(&mut self, it: &BindingIdentifier<'a>) {
        self.identifier(&it.name, Parent::Other);
    }

    fn visit_identifier_name(&mut self, it: &IdentifierName<'a>) {
        self.identifier(&it.name, Parent::Other);
    }

    fn visit_label_identifier(&mut self, it: &LabelIdentifier<'a>) {
        self.identifier(&it.name, Parent::Other);
    }

    // ESTree's `MetaProperty` holds two identifiers.
    fn visit_import_meta(&mut self, _it: &ImportMeta) {
        self.identifier("import", Parent::Other);
        self.identifier("meta", Parent::Other);
    }

    fn visit_new_target(&mut self, _it: &NewTarget) {
        self.identifier("new", Parent::Other);
        self.identifier("target", Parent::Other);
    }

    fn visit_jsx_opening_element(&mut self, it: &JSXOpeningElement<'a>) {
        let mut path = Vec::new();
        let base = match &it.name {
            JSXElementName::Identifier(id) => Some(id.name.as_str()),
            JSXElementName::IdentifierReference(id) => Some(id.name.as_str()),
            JSXElementName::MemberExpression(member) => {
                let mut member: &JSXMemberExpression<'a> = member;
                loop {
                    path.push(member.property.name.as_str());
                    match &member.object {
                        JSXMemberExpressionObject::MemberExpression(inner) => member = inner,
                        JSXMemberExpressionObject::IdentifierReference(id) => break Some(id.name.as_str()),
                        JSXMemberExpressionObject::ThisExpression(_) => break None,
                    }
                }
            }
            JSXElementName::NamespacedName(_) | JSXElementName::ThisExpression(_) => None,
        };
        path.reverse();
        let mut held = base.and_then(|name| self.bindings.get(name).copied());
        for part in path {
            let Some(now) = held else { break };
            // The patch of One: as a member read, a JSX member is a safe static read.
            if !self.allowed(now, part) {
                self.all();
            }
            self.usage.names.insert(part.to_string());
            held = step(now, part);
        }
        // The patch of One: an element whose type is a namespace (`<One />`, `<One.iOS />`) hands it to React.
        if held.is_some() {
            self.all();
        }
        for attribute in &it.attributes {
            self.visit_jsx_attribute_item(attribute);
        }
    }

    fn visit_jsx_closing_element(&mut self, _it: &JSXClosingElement<'a>) {}

    fn visit_jsx_attribute(&mut self, it: &JSXAttribute<'a>) {
        if let JSXAttributeName::Identifier(name) = &it.name {
            self.key(&name.name);
        }
        if let Some(value) = &it.value {
            self.visit_jsx_attribute_value(value);
        }
    }

    fn visit_jsx_member_expression(&mut self, _it: &JSXMemberExpression<'a>) {}

    fn visit_jsx_identifier(&mut self, _it: &JSXIdentifier<'a>) {}

    fn visit_jsx_namespaced_name(&mut self, _it: &JSXNamespacedName<'a>) {}

    fn visit_object_property(&mut self, it: &ObjectProperty<'a>) {
        self.property_key(&it.key, it.computed);
        self.visit_expression(&it.value);
    }

    fn visit_binding_property(&mut self, it: &BindingProperty<'a>) {
        self.property_key(&it.key, it.computed);
        self.visit_binding_pattern(&it.value);
    }

    fn visit_assignment_target_property_identifier(&mut self, it: &AssignmentTargetPropertyIdentifier<'a>) {
        self.key(&it.binding.name);
        self.visit_identifier_reference(&it.binding);
        if let Some(init) = &it.init {
            self.visit_expression(init);
        }
    }

    fn visit_assignment_target_property_property(&mut self, it: &AssignmentTargetPropertyProperty<'a>) {
        self.property_key(&it.name, it.computed);
        self.visit_assignment_target_maybe_default(&it.binding);
    }

    // The patch of One: a decorator of a class member is read (One's property case visits it, then the key and the
    // value).
    fn visit_method_definition(&mut self, it: &MethodDefinition<'a>) {
        if it.r#type == MethodDefinitionType::TSAbstractMethodDefinition {
            return;
        }
        self.visit_decorators(&it.decorators);
        self.property_key(&it.key, it.computed);
        self.visit_function(&it.value, ScopeFlags::Function);
    }

    fn visit_property_definition(&mut self, it: &PropertyDefinition<'a>) {
        if it.r#type == PropertyDefinitionType::TSAbstractPropertyDefinition {
            return;
        }
        self.visit_decorators(&it.decorators);
        self.property_key(&it.key, it.computed);
        if let Some(value) = &it.value {
            self.visit_expression(value);
        }
    }

    // One's generic walk: the decorators, the key as a read (an identifier key is no key of the catalog), the value.
    fn visit_accessor_property(&mut self, it: &AccessorProperty<'a>) {
        if it.r#type == AccessorPropertyType::TSAbstractAccessorProperty {
            return;
        }
        self.visit_decorators(&it.decorators);
        self.visit_property_key(&it.key);
        if let Some(value) = &it.value {
            self.visit_expression(value);
        }
    }

    // A declared function and an overload have no body: ESTree gives them a TypeScript type, which One does not read.
    fn visit_function(&mut self, it: &Function<'a>, flags: ScopeFlags) {
        if matches!(it.r#type, FunctionType::TSDeclareFunction | FunctionType::TSEmptyBodyFunctionExpression) {
            return;
        }
        walk::walk_function(self, it, flags);
    }

    // ESTree gives a plain parameter its decorators on the identifier; the patch of One reads them there. A parameter
    // property, a default value and a pattern have their decorators on a node that One walks.
    fn visit_formal_parameter(&mut self, it: &FormalParameter<'a>) {
        self.visit_decorators(&it.decorators);
        self.visit_binding_pattern(&it.pattern);
        if let Some(initializer) = &it.initializer {
            self.visit_expression(initializer);
        }
    }

    fn visit_string_literal(&mut self, it: &StringLiteral<'a>) {
        self.key(&literal_text(it));
    }

    fn visit_template_literal(&mut self, it: &TemplateLiteral<'a>) {
        if it.expressions.is_empty()
            && let Some(cooked) = it.quasis.first().and_then(|q| q.value.cooked)
            && let Some(text) = cooked.as_str()
        {
            self.key(text);
        }
        walk::walk_template_literal(self, it);
    }

    // ESTree's `declare global` has the identifier `global`.
    fn visit_ts_global_declaration(&mut self, it: &TSGlobalDeclaration<'a>) {
        self.identifier("global", Parent::Other);
        walk::walk_ts_global_declaration(self, it);
    }

    // Types hold no value: One reads no TypeScript node but those of its `valueTs`, and no `typeAnnotation`,
    // `returnType`, `typeParameters` or `typeArguments`.
    fn visit_ts_type(&mut self, _it: &TSType<'a>) {}

    fn visit_ts_type_annotation(&mut self, _it: &TSTypeAnnotation<'a>) {}

    fn visit_ts_type_parameter_declaration(&mut self, _it: &TSTypeParameterDeclaration<'a>) {}

    fn visit_ts_type_parameter_instantiation(&mut self, _it: &TSTypeParameterInstantiation<'a>) {}

    fn visit_ts_interface_declaration(&mut self, _it: &TSInterfaceDeclaration<'a>) {}

    fn visit_ts_type_alias_declaration(&mut self, _it: &TSTypeAliasDeclaration<'a>) {}

    fn visit_ts_index_signature(&mut self, _it: &TSIndexSignature<'a>) {}

    fn visit_ts_class_implements(&mut self, _it: &TSClassImplements<'a>) {}

    fn visit_ts_this_parameter(&mut self, _it: &TSThisParameter<'a>) {}

    fn visit_ts_namespace_export_declaration(&mut self, _it: &TSNamespaceExportDeclaration<'a>) {}

    fn visit_ts_external_module_reference(&mut self, _it: &TSExternalModuleReference<'a>) {}

    fn visit_ts_qualified_name(&mut self, _it: &TSQualifiedName<'a>) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    const CATALOG: &str = r#"{ "groups": {
        "maps": { "components": ["OneNativeMap"], "hybrids": ["OneLocation"], "uses": ["Map", "Location"], "modifiers": ["mapStyle"] },
        "media": { "components": ["OneNativeCamera"], "hybrids": ["OneAudio"], "uses": ["Camera"] }
    } }"#;

    fn files(own: PathBuf) -> OneLinkFiles {
        let sdk = SdkManifest::parse(r#"{"generation": "0123456789abcdef", "frameworks": ["AVKit"]}"#).unwrap();
        let members = Arc::new(OneMembers::new(&own.join("dist/esm/one-shared.native.js")));
        OneLinkFiles { catalog: Arc::new(LinkCatalog::parse(CATALOG).unwrap()), sdk: Arc::new(sdk), own: vec![own], members }
    }

    #[test]
    fn a_module_of_one_itself_or_a_virtual_module_is_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let one = dir.path().join("app/node_modules/one");
        let scan = LinkScan::new(files(one.clone()));
        scan.module(&one.join("dist/index.js").display().to_string(), "export const a = { mapStyle: 1 }");
        scan.module("\0virtual", "export const a = { mapStyle: 1 }");
        scan.module("virtual:x", "export const a = { mapStyle: 1 }");
        assert_eq!(scan.finish(""), IosLinkSet::default());
        // An app module is read; the rewrite of the fixture's One follows `One.iOS.Map` (no escape, so no guard).
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../e2e-native/fixture/node_modules/one");
        let mut app_files = files(one);
        app_files.members = Arc::new(OneMembers::new(&fixture.join("dist/esm/one-shared.native.js")));
        let scan = LinkScan::new(app_files);
        scan.module(&dir.path().join("app/app/a.tsx").display().to_string(), "import { One } from 'one'\nexport const m = One.iOS.Map\n");
        assert!(scan.escapes.lock().unwrap().is_empty(), "{:?}", scan.escapes.lock().unwrap());
        assert_eq!(scan.finish("callSDK('AVKit_0123456789abcdef')"), IosLinkSet::new(["maps".into()], ["AVKit".into()]));
    }

    /// Review of Task 13, finding 1 (the second guard): a module whose member rewrite reports an escape counts every
    /// group, also when the analysis found it safe.
    #[test]
    fn a_module_that_the_rewrite_cannot_follow_counts_every_group() {
        let one = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../e2e-native/fixture/node_modules/one");
        assert!(one.join("dist/esm/one-shared.native.js").is_file(), "run pnpm install --frozen-lockfile in e2e-native/fixture");
        // `Camera` is a name of the catalog, but not a member of One's object: the rewrite cannot follow the read.
        let code = "import { One } from 'one'\nexport const c = One.Camera\n";
        let catalog = LinkCatalog::parse(CATALOG).unwrap();
        let mut usage = LinkUsage::default();
        let members = OneMembers::new(&one.join("dist/esm/one-shared.native.js"));
        catalog.analyze_module(code, "/app/src/x.ts", &|path| members.resolves(path), &mut usage);
        assert!(!usage.all, "the analysis alone finds the module safe");
        let scan = LinkScan::new(files(one));
        scan.module("/app/src/x.ts", code);
        assert!(!scan.escapes.lock().unwrap().is_empty(), "the rewrite reports an escape");
        let every: Vec<String> = LinkCatalog::parse(CATALOG).unwrap().groups;
        assert_eq!(scan.finish("").groups, every);
    }

    #[test]
    fn a_dom_component_of_any_module_adds_the_web_group() {
        let scan = LinkScan::new(files(PathBuf::from("/nowhere/one")));
        scan.module("/app/src/w.tsx?x", "'use dom'\nexport default function W() { return <div /> }\n");
        assert_eq!(scan.finish("").groups, ["web"]);
    }

    #[test]
    fn the_test_for_a_one_entry_point_is_ones() {
        // The patch of One also takes a backtick (`` require(`one`) ``).
        for code in ["'one'", "\"one\"", "'one/native'", "\"one/x'", "'one/'", "`one`", "`one/x`"] {
            assert!(names_one_entry(code), "{code}");
        }
        for code in ["one", "'ones'", "'one", "'one/x", "`one", "'@x/one'", "'none'"] {
            assert!(!names_one_entry(code), "{code}");
        }
        for specifier in ["one", "one/", "one/native", "one/a/b"] {
            assert!(one_source(specifier), "{specifier}");
        }
        for specifier in ["ones", "@x/one", "one/\nx", " one", "One"] {
            assert!(!one_source(specifier), "{specifier}");
        }
    }

    #[test]
    fn the_binary_link_set_is_read_by_the_rule_of_ones_pod() {
        let dir = tempfile::tempdir().unwrap();
        let catalog = LinkCatalog::parse(CATALOG).unwrap();
        assert!(matches!(binary_link_set(dir.path(), &catalog), Err(BuildError::IosLinkSetMissing)));
        std::fs::create_dir(dir.path().join("ios")).unwrap();
        let write = |text: &str| std::fs::write(dir.path().join(LINK_SET_FILE), text).unwrap();
        // One writes the file without frameworks when its bundler gave no report.
        write(r#"{"groups": ["media", "maps", "maps"]}"#);
        assert_eq!(binary_link_set(dir.path(), &catalog).unwrap(), IosLinkSet::new(["maps".into(), "media".into()], []));
        write(r#"{"groups": ["maps"], "frameworks": ["AVKit"]}"#);
        assert_eq!(
            binary_link_set(dir.path(), &catalog).unwrap().fingerprint_line(),
            "ios-link-set groups=[\"maps\"] frameworks=[\"AVKit\"]"
        );
        for bad in ["{", r#"{"frameworks": []}"#, r#"{"groups": [1]}"#, r#"{"groups": ["maps"], "frameworks": "x"}"#] {
            write(bad);
            assert_eq!(binary_link_set(dir.path(), &catalog).unwrap_err().code(), "ios_link_set_invalid", "{bad}");
        }
    }
}
