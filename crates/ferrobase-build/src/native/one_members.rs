//! One's member rewrite of the iOS production bundle: a port of `one` 2.24.0 `src/vite/plugins/oneNativeMembers.ts`
//! (MIT).
//!
//! One's object (`One`, in `dist/esm/one-shared.native.js`) holds every platform namespace of One, and each namespace
//! imports its native backends and SDK bindings. In an iOS production build, One's plugin rewrites each read
//! `One.X.Y` of app code into an import of the module that defines it, following One's re-export barrels and frozen
//! namespace objects across files. The bundle then reaches only the namespaces that the app reads, One's object leaves
//! the bundle, and the SDK frameworks of the iOS link set are those of the namespaces that the app reads
//! (`super::link_set`). A read that the rewrite cannot follow is an escape: then One's object stays, and One counts
//! every framework of the bundle.
//!
//! The port follows One's code step for step over the `oxc` AST: the same module loading (top-level imports,
//! re-exports, star exports and `const` values of One's files), the same resolution (`resolveExport`, `descend`,
//! `member`), and on the app module the same roots, aliases, shadows, rewrite and count of references, with the same
//! escapes. The output text is One's: each read is replaced in place, and the imports are written after the last
//! import of the module. `tools/one-link-set-vectors.mjs` runs One's own rewrite on the cases of
//! `tests/fixture-ota/one-members-vectors.json`, and the test `native_link_set` gives each case to this port.
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::{Arc, Mutex, PoisonError},
};

use oxc::{
    allocator::Allocator,
    ast::ast::{
        AccessorProperty, AssignmentExpression, AssignmentTarget, AssignmentTargetPropertyProperty, BindingPattern, BindingProperty,
        BreakStatement, CatchClause, Class, ClassType, ComputedMemberExpression, ContinueStatement, Declaration, ExportSpecifier,
        Expression, FormalParameter, FormalParameterRest, Function, FunctionType, IdentifierName, IdentifierReference, ImportDeclaration,
        ImportDeclarationSpecifier, ImportMeta, JSXClosingElement, JSXElementName, JSXIdentifier, JSXMemberExpression,
        JSXMemberExpressionObject, JSXOpeningElement, LabelIdentifier, LabeledStatement, MethodDefinition, MethodDefinitionType,
        ModuleDeclaration, ModuleExportName, NewTarget, ObjectProperty, ObjectPropertyKind, PrivateFieldExpression, Program,
        PropertyDefinition, PropertyDefinitionType, PropertyKey, PropertyKind, SimpleAssignmentTarget, Statement, StaticMemberExpression,
        StringLiteral, TSExternalModuleDeclaration, TSGlobalDeclaration, TSIndexSignatureName, TSInterfaceDeclaration,
        TSNamespaceDeclaration, TSType, TSTypeAliasDeclaration, TSTypeAnnotation, TSTypeParameterDeclaration, TSTypeParameterInstantiation,
        UnaryExpression, UnaryOperator, UpdateExpression, VariableDeclaration, VariableDeclarationKind, VariableDeclarator,
    },
    ast_visit::{Visit, walk},
    parser::Parser,
    span::{GetSpan, SourceType, Span},
    syntax::scope::ScopeFlags,
};

/// The export `imported` of the module `source` (a path, or a package name that One's walk does not follow). `*` is the
/// namespace of the module.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Binding {
    source: String,
    imported: String,
}

/// The part of an expression of One's files that the resolution reads (One's walk reads ESTree nodes in place).
#[derive(Debug, Clone)]
enum Val {
    Ident(String),
    /// A member read: the object, and the property name when it is not computed.
    Member(Box<Val>, Option<String>),
    /// A call: the callee and the first argument.
    Call(Box<Val>, Option<Box<Val>>),
    /// `test ? consequent : alternate`; `test` as One reads it: a comparison of `<x>.OS` with a text.
    Cond(Option<(String, bool)>, Box<Val>, Box<Val>),
    Object(Vec<Prop>),
    Other,
}

#[derive(Debug, Clone)]
enum Prop {
    /// A property that is not computed: its name, its kind, its value, and for an accessor the callee of a body
    /// `return f()`.
    Named {
        name: String,
        init: bool,
        value: Val,
        getter_call: Option<String>,
    },
    Computed,
    Spread(Val),
}

/// One module of One's package, as One's `load` reads it.
#[derive(Debug)]
struct Module {
    path: String,
    imports: HashMap<String, Binding>,
    values: HashMap<String, Val>,
    /// In the order of the file (One's `Map`).
    exports: Vec<(String, String)>,
    reexports: HashMap<String, Binding>,
    stars: Vec<String>,
}

/// A read that the resolution found: the binding, how many names of the path it consumed, whether the binding is a
/// function to call (a getter), and the names to read off it.
#[derive(Debug, Clone)]
struct Found {
    binding: Binding,
    consumed: i64,
    call: bool,
    suffix: Vec<String>,
}

fn val(expression: &Expression<'_>) -> Val {
    match expression {
        Expression::Identifier(id) => Val::Ident(id.name.to_string()),
        Expression::StaticMemberExpression(m) => Val::Member(Box::new(val(&m.object)), Some(m.property.name.to_string())),
        Expression::PrivateFieldExpression(m) => Val::Member(Box::new(val(&m.object)), Some(m.field.name.to_string())),
        Expression::ComputedMemberExpression(m) => Val::Member(Box::new(val(&m.object)), None),
        Expression::CallExpression(call) => {
            let first = call.arguments.first().and_then(|a| a.as_expression()).map(|e| Box::new(val(e)));
            Val::Call(Box::new(val(&call.callee)), first)
        }
        Expression::ConditionalExpression(c) => {
            let test = match &c.test {
                Expression::BinaryExpression(b) => {
                    let os = matches!(&b.left, Expression::StaticMemberExpression(m) if m.property.name == "OS");
                    let op = b.operator.as_str();
                    match (&b.right, os, op) {
                        (Expression::StringLiteral(s), true, "===" | "!==") => Some((text(s), op == "===")),
                        _ => None,
                    }
                }
                _ => None,
            };
            Val::Cond(test, Box::new(val(&c.consequent)), Box::new(val(&c.alternate)))
        }
        Expression::ObjectExpression(object) => Val::Object(object.properties.iter().map(prop).collect()),
        _ => Val::Other,
    }
}

fn prop(property: &ObjectPropertyKind<'_>) -> Prop {
    let ObjectPropertyKind::ObjectProperty(p) = property else {
        let ObjectPropertyKind::SpreadProperty(spread) = property else { return Prop::Computed };
        return Prop::Spread(val(&spread.argument));
    };
    if p.computed {
        return Prop::Computed;
    }
    let Some(name) = key_name(&p.key) else { return Prop::Computed };
    let getter_call = match (&p.kind, &p.value) {
        (PropertyKind::Get, Expression::FunctionExpression(f)) => f.body.as_ref().and_then(|body| match body.statements.as_slice() {
            [Statement::ReturnStatement(ret)] => match &ret.argument {
                Some(Expression::CallExpression(call)) if call.arguments.is_empty() => match &call.callee {
                    Expression::Identifier(id) => Some(id.name.to_string()),
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        }),
        _ => None,
    };
    Prop::Named { name, init: p.kind == PropertyKind::Init, value: val(&p.value), getter_call }
}

/// `property.key.name ?? property.key.value` of a key that is not computed.
fn key_name(key: &PropertyKey<'_>) -> Option<String> {
    match key {
        PropertyKey::StaticIdentifier(id) => Some(id.name.to_string()),
        PropertyKey::StringLiteral(s) => Some(text(s)),
        PropertyKey::NumericLiteral(n) => Some(n.value.to_string()),
        _ => None,
    }
}

/// The syntax of a module by its file name, as One's `analyzeModule` and `oneNativeMembers` choose it: `.tsx` is TSX,
/// `.ts`, `.mts` and `.cts` are TypeScript, any other is JavaScript with JSX.
pub(crate) fn source_type(filename: &str) -> SourceType {
    if filename.ends_with(".tsx") {
        SourceType::tsx()
    } else if [".ts", ".mts", ".cts"].iter().any(|end| filename.ends_with(end)) {
        SourceType::ts()
    } else {
        SourceType::jsx()
    }
}

/// The value of a string literal (a lone surrogate, which no file name holds, as `\u{FFFD}`).
fn text(literal: &StringLiteral<'_>) -> String {
    literal.value.as_str().map_or_else(|| literal.value.display().to_string(), String::from)
}

fn export_name(name: &ModuleExportName<'_>) -> String {
    match name {
        ModuleExportName::IdentifierName(n) => n.name.to_string(),
        ModuleExportName::IdentifierReference(n) => n.name.to_string(),
        ModuleExportName::StringLiteral(s) => text(s),
    }
}

/// One's member resolution over the files of One's package, for one `one-shared.native.js`.
#[derive(Debug)]
pub(crate) struct OneMembers {
    /// `dist/esm/one-shared.native.js`, as One's plugin names it.
    shared: String,
    platform: &'static str,
    modules: Mutex<HashMap<String, Option<Arc<Module>>>>,
}

/// The result of the rewrite of one module.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Rewritten {
    /// The new code; none when the module stays as it is.
    pub(crate) code: Option<String>,
    /// The escapes: reads of One that the rewrite leaves in place.
    pub(crate) escapes: Vec<String>,
    /// The modules that the new imports name (files of One, by absolute path).
    pub(crate) imports: Vec<String>,
}

impl OneMembers {
    pub(crate) fn new(shared: &Path) -> Self {
        OneMembers { shared: shared.display().to_string(), platform: "ios", modules: Mutex::default() }
    }

    /// The module that an import of `specifier` from `path` names: a relative specifier as the native bundler picks a
    /// file (One's `from`), any other as it is.
    fn from(&self, path: &str, specifier: &str) -> String {
        if !specifier.starts_with('.') {
            return specifier.to_string();
        }
        let base = crate::sources::normalize(&Path::new(path).parent().unwrap_or(Path::new("/")).join(specifier)).display().to_string();
        let platform = self.platform;
        let suffixes = [
            String::new(),
            format!(".{platform}.js"),
            ".native.js".into(),
            ".js".into(),
            format!("/index.{platform}.js"),
            "/index.native.js".into(),
            "/index.js".into(),
        ];
        suffixes.iter().map(|suffix| format!("{base}{suffix}")).find(|candidate| Path::new(candidate).is_file()).unwrap_or(base)
    }

    /// One's `load`: the top-level imports, exports and values of a file of One; none when it cannot be read.
    fn load(&self, path: &str) -> Option<Arc<Module>> {
        if let Some(found) = self.modules.lock().unwrap_or_else(PoisonError::into_inner).get(path) {
            return found.clone();
        }
        let module = std::fs::read_to_string(path).ok().map(|code| Arc::new(self.parse_module(path, &code)));
        self.modules.lock().unwrap_or_else(PoisonError::into_inner).insert(path.to_string(), module.clone());
        module
    }

    fn parse_module(&self, path: &str, code: &str) -> Module {
        let mut module = Module {
            path: path.to_string(),
            imports: HashMap::new(),
            values: HashMap::new(),
            exports: Vec::new(),
            reexports: HashMap::new(),
            stars: Vec::new(),
        };
        let allocator = Allocator::default();
        let parsed = Parser::new(&allocator, code, SourceType::mjs()).parse();
        let mut export =
            |module: &mut Module, exported: String, local: String| match module.exports.iter_mut().find(|(name, _)| *name == exported) {
                Some(entry) => entry.1 = local,
                None => module.exports.push((exported, local)),
            };
        for statement in &parsed.program.body {
            let Some(declaration) = statement.as_module_declaration() else {
                self.statement_values(&mut module, statement, false, &mut export);
                continue;
            };
            match declaration {
                ModuleDeclaration::ExportAllDeclaration(e) => {
                    let source = self.from(path, &text(&e.source));
                    match &e.exported {
                        Some(exported) => {
                            module.reexports.insert(export_name(exported), Binding { source, imported: "*".into() });
                        }
                        None => module.stars.push(source),
                    }
                }
                ModuleDeclaration::ExportFromDeclaration(e) => {
                    let source = self.from(path, &text(&e.source));
                    for item in &e.specifiers {
                        module
                            .reexports
                            .insert(export_name(&item.exported), Binding { source: source.clone(), imported: export_name(&item.local) });
                    }
                }
                ModuleDeclaration::ExportNamedDeclaration(e) => {
                    for item in &e.specifiers {
                        export(&mut module, export_name(&item.exported), export_name(&item.local));
                    }
                }
                ModuleDeclaration::ExportDeclaration(e) => self.declaration_values(&mut module, &e.declaration, &mut export),
                ModuleDeclaration::ImportDeclaration(i) => {
                    let source = self.from(path, &text(&i.source));
                    for item in i.specifiers.iter().flatten() {
                        let (local, imported) = match item {
                            ImportDeclarationSpecifier::ImportSpecifier(s) => (s.local.name.to_string(), export_name(&s.imported)),
                            ImportDeclarationSpecifier::ImportDefaultSpecifier(s) => (s.local.name.to_string(), "default".into()),
                            ImportDeclarationSpecifier::ImportNamespaceSpecifier(s) => (s.local.name.to_string(), "*".into()),
                        };
                        module.imports.insert(local, Binding { source: source.clone(), imported });
                    }
                }
                _ => {}
            }
        }
        module
    }

    fn statement_values(
        &self,
        module: &mut Module,
        statement: &Statement<'_>,
        exported: bool,
        export: &mut impl FnMut(&mut Module, String, String),
    ) {
        if let Statement::VariableDeclaration(declaration) = statement {
            Self::variables(module, declaration, exported, export);
        }
    }

    fn variables(
        module: &mut Module,
        declaration: &VariableDeclaration<'_>,
        exported: bool,
        export: &mut impl FnMut(&mut Module, String, String),
    ) {
        for declarator in &declaration.declarations {
            if let BindingPattern::BindingIdentifier(id) = &declarator.id {
                if let Some(init) = &declarator.init {
                    module.values.insert(id.name.to_string(), val(init));
                }
                if exported {
                    export(module, id.name.to_string(), id.name.to_string());
                }
            }
        }
    }

    fn declaration_values(&self, module: &mut Module, declaration: &Declaration<'_>, export: &mut impl FnMut(&mut Module, String, String)) {
        let id = match declaration {
            Declaration::VariableDeclaration(v) => return Self::variables(module, v, true, export),
            Declaration::FunctionDeclaration(f) => f.id.as_ref().map(|id| id.name.to_string()),
            Declaration::ClassDeclaration(c) => c.id.as_ref().map(|id| id.name.to_string()),
            Declaration::TSEnumDeclaration(e) => Some(e.id.name.to_string()),
            Declaration::TSTypeAliasDeclaration(t) => Some(t.id.name.to_string()),
            Declaration::TSInterfaceDeclaration(t) => Some(t.id.name.to_string()),
            _ => None,
        };
        if let Some(id) = id {
            export(module, id.clone(), id);
        }
    }

    /// One's `resolveExport`: the binding of the file of One that defines export `name` of `source`, or none when that
    /// module lacks it. A re-export of a package stays at the file that re-exports it.
    fn resolve_export(&self, source: &str, name: &str, seen: &mut HashSet<String>) -> Option<Binding> {
        let module = self.load(source)?;
        if !seen.insert(source.to_string()) {
            return None;
        }
        let here = Binding { source: source.to_string(), imported: name.to_string() };
        let follow = |this: &Self, binding: &Binding, seen: &mut HashSet<String>| {
            if this.load(&binding.source).is_none() {
                here.clone()
            } else if binding.imported == "*" {
                binding.clone()
            } else {
                this.resolve_export(&binding.source, &binding.imported, seen).unwrap_or_else(|| here.clone())
            }
        };
        if let Some(reexport) = module.reexports.get(name) {
            return Some(follow(self, reexport, seen));
        }
        if let Some((_, local)) = module.exports.iter().find(|(exported, _)| exported == name) {
            return Some(match module.imports.get(local) {
                Some(imported) if !module.values.contains_key(local) => follow(self, imported, seen),
                _ => here,
            });
        }
        for star in &module.stars {
            if self.load(star).is_none() {
                return Some(here);
            }
            if let Some(found) = self.resolve_export(star, name, seen) {
                return Some(found);
            }
        }
        None
    }

    fn bind(&self, imported: &Binding) -> Option<Binding> {
        self.load(&imported.source)?;
        if imported.imported == "*" {
            return Some(imported.clone());
        }
        Some(self.resolve_export(&imported.source, &imported.imported, &mut HashSet::new()).unwrap_or_else(|| imported.clone()))
    }

    /// One's `descend`: reads `path` off the value bound to `binding`, as deep as the defining modules show.
    fn descend(&self, binding: Binding, path: &[String], consumed: i64) -> Option<Found> {
        let found = |binding: Binding, consumed| Found { binding, consumed, call: false, suffix: Vec::new() };
        let Some(target) = self.load(&binding.source) else { return Some(found(binding, consumed)) };
        if path.is_empty() {
            return Some(found(binding, consumed));
        }
        if binding.imported == "*" {
            let inner = self.resolve_export(&binding.source, &path[0], &mut HashSet::new())?;
            return self.descend(inner, &path[1..], consumed + 1);
        }
        let local = target.exports.iter().find(|(exported, _)| *exported == binding.imported).map_or("", |(_, local)| local.as_str());
        let value = target.values.get(local);
        if let Some(value) = value
            && let Some(result) = self.member(&target, value, path, consumed)
        {
            return Some(result);
        }
        // An object literal that holds path[0] after any spread reads it off the binding.
        let object = match value {
            Some(Val::Call(callee, first)) if matches!(callee.as_ref(), Val::Member(_, Some(p)) if p == "freeze") => first.as_deref(),
            other => other,
        };
        if let Some(Val::Object(properties)) = object {
            let last = properties.iter().rposition(|p| match p {
                Prop::Spread(_) => true,
                Prop::Named { name, .. } => *name == path[0],
                Prop::Computed => false,
            });
            if let Some(index) = last
                && matches!(properties[index], Prop::Named { .. })
            {
                return Some(Found { binding, consumed: consumed + 1, call: false, suffix: vec![path[0].clone()] });
            }
        }
        Some(found(binding, consumed))
    }

    /// One's `member`.
    fn member(&self, module: &Module, expression: &Val, path: &[String], consumed: i64) -> Option<Found> {
        match expression {
            Val::Ident(name) => {
                if let Some(imported) = module.imports.get(name) {
                    let binding = self.bind(imported)?;
                    return self.descend(binding, path, consumed);
                }
                let found = module.values.get(name).and_then(|value| self.member(module, value, path, consumed));
                if found.is_some() || module.path == self.shared {
                    return found;
                }
                // An exported local that the walk cannot see into is imported as it is.
                module.exports.iter().find(|(_, local)| local == name).map(|(exported, _)| Found {
                    binding: Binding { source: module.path.clone(), imported: exported.clone() },
                    consumed,
                    call: false,
                    suffix: Vec::new(),
                })
            }
            Val::Call(callee, first) => match callee.as_ref() {
                Val::Member(object, Some(property))
                    if property == "freeze" && matches!(object.as_ref(), Val::Ident(o) if o == "Object") =>
                {
                    // One reads `expression.arguments[0]`: a call with no argument reads nothing.
                    first.as_deref().and_then(|first| self.member(module, first, path, consumed))
                }
                _ => None,
            },
            Val::Member(object, Some(property)) => {
                let mut longer = vec![property.clone()];
                longer.extend_from_slice(path);
                let found = self.member(module, object, &longer, consumed - 1)?;
                if found.consumed >= consumed {
                    return Some(found);
                }
                // `Open.openSettings` of a local that the module does not export reads off `Open`.
                if found.call || found.consumed < consumed - 1 {
                    return None;
                }
                let mut suffix = found.suffix.clone();
                suffix.push(property.clone());
                Some(Found { consumed, suffix, ..found })
            }
            Val::Cond(test, consequent, alternate) => {
                let (value, equal) = test.as_ref()?;
                let branch = if (value == self.platform) == *equal { consequent } else { alternate };
                self.member(module, branch, path, consumed)
            }
            Val::Object(properties) if !path.is_empty() => {
                for property in properties.iter().rev() {
                    match property {
                        Prop::Named { name, init, value, getter_call } if *name == path[0] => {
                            if *init {
                                return self.member(module, value, &path[1..], consumed + 1);
                            }
                            let binding = getter_call.as_ref().and_then(|callee| module.imports.get(callee)).and_then(|i| self.bind(i));
                            return binding.map(|binding| Found { binding, consumed: consumed + 1, call: true, suffix: Vec::new() });
                        }
                        Prop::Spread(argument) => {
                            if let Some(found) = self.member(module, argument, path, consumed)
                                && found.consumed > consumed
                            {
                                return Some(found);
                            }
                        }
                        _ => {}
                    }
                }
                None
            }
            _ => None,
        }
    }

    /// `member(shared, One, path)`: how far One's object resolves `One.<path>`.
    fn resolve_one(&self, path: &[String]) -> Option<Found> {
        let shared = self.load(&self.shared)?;
        let one = shared.values.get("One")?;
        self.member(&shared, one, path, 0)
    }

    /// Whether One's object resolves `One.<path>` whole (the patch of One: `resolves`). The link-set analysis takes
    /// a static read of such a member as safe, from this same member table.
    pub(crate) fn resolves(&self, path: &[String]) -> bool {
        self.resolve_one(path).is_some_and(|found| found.consumed == count(path.len()))
    }

    /// One's rewrite of the module `id` (its code `source`).
    pub(crate) fn rewrite(&self, source: &str, id: &str) -> Rewritten {
        let mut escapes = Vec::new();
        if names_one_dynamically(source) {
            escapes.push("dynamic or re-exported one".to_string());
        }
        let allocator = Allocator::default();
        let parsed = Parser::new(&allocator, source, source_type(id)).parse();
        if parsed.fatal_error || parsed.diagnostics.has_errors() {
            escapes.push("parse error".into());
            return Rewritten { escapes, ..Rewritten::default() };
        }
        let mut app = App::new(self, source);
        app.escapes = escapes;
        app.run(&parsed.program)
    }
}

/// `name.<prefix>.rest` reads `One.<base>.rest`.
#[derive(Debug, Clone)]
struct Root {
    prefix: Vec<String>,
    base: Vec<String>,
}

/// A chain of non-computed member reads: the names from the root out, the span of each member node, and the root.
struct Chain {
    root_name: Option<String>,
    path: Vec<String>,
    spans: Vec<Span>,
    root_span: Span,
}

/// The rewrite of one app module.
struct App<'m, 's> {
    members: &'m OneMembers,
    source: &'s str,
    roots: HashMap<String, Root>,
    escapes: Vec<String>,
    /// The spans of the alias declarators.
    aliases: Vec<(Span, String, Span, Option<String>)>,
    escaped: HashSet<String>,
    added: Vec<(Binding, String)>,
    edits: Vec<(Span, String)>,
    rewritten: usize,
}

impl<'m, 's> App<'m, 's> {
    fn new(members: &'m OneMembers, source: &'s str) -> Self {
        App {
            members,
            source,
            roots: HashMap::new(),
            escapes: Vec::new(),
            aliases: Vec::new(),
            escaped: HashSet::new(),
            added: Vec::new(),
            edits: Vec::new(),
            rewritten: 0,
        }
    }

    /// A position of the source in UTF-16 units, as One's parser gives it.
    fn position(&self, byte: u32) -> usize {
        self.source.get(..byte as usize).map_or(0, |text| text.encode_utf16().count())
    }

    fn kept(&mut self, name: &str, reason: String) {
        self.escaped.insert(name.to_string());
        self.escapes.push(reason);
    }

    fn one_path(&self, chain: &Chain) -> Option<Vec<String>> {
        let read = self.roots.get(chain.root_name.as_deref()?)?;
        if read.prefix.iter().enumerate().all(|(i, name)| chain.path.get(i) == Some(name)) {
            let mut path = read.base.clone();
            path.extend(chain.path.iter().skip(read.prefix.len()).cloned());
            Some(path)
        } else {
            None
        }
    }

    fn run(&mut self, program: &Program<'_>) -> Rewritten {
        for statement in &program.body {
            let Statement::ImportDeclaration(import) = statement else { continue };
            if import.source.value != "one" || import.import_kind.is_type() {
                continue;
            }
            for item in import.specifiers.iter().flatten() {
                match item {
                    ImportDeclarationSpecifier::ImportSpecifier(s) if !s.import_kind.is_type() && export_name(&s.imported) == "One" => {
                        self.roots.insert(s.local.name.to_string(), Root { prefix: Vec::new(), base: Vec::new() });
                    }
                    ImportDeclarationSpecifier::ImportNamespaceSpecifier(s) => {
                        self.roots.insert(s.local.name.to_string(), Root { prefix: vec!["One".into()], base: Vec::new() });
                    }
                    _ => {}
                }
            }
        }
        if self.roots.is_empty() {
            return Rewritten { escapes: std::mem::take(&mut self.escapes), ..Rewritten::default() };
        }
        // A module-level `const Swift = One.iOS` that names an object the rewrite cannot import whole reads like One.
        for statement in &program.body {
            let Statement::VariableDeclaration(declaration) = statement else { continue };
            if declaration.kind != VariableDeclarationKind::Const {
                continue;
            }
            for declarator in &declaration.declarations {
                let (BindingPattern::BindingIdentifier(id), Some(init)) = (&declarator.id, &declarator.init) else { continue };
                let chain = expression_chain(init);
                let Some(path) = self.one_path(&chain).filter(|p| !p.is_empty()) else { continue };
                if self.members.resolve_one(&path).is_some_and(|f| f.consumed == count(path.len())) {
                    continue;
                }
                self.roots.insert(id.name.to_string(), Root { prefix: Vec::new(), base: path });
                self.aliases.push((declarator.span, id.name.to_string(), init.span(), chain.root_name.clone()));
            }
        }
        let imported = self.roots.len();
        let mut shadows = Shadows { roots: &mut self.roots, aliases: self.aliases.iter().map(|a| a.0).collect() };
        shadows.visit_program(program);
        if self.roots.len() < imported {
            self.escapes.push("shadowed One".into());
        }
        let alias_spans: Vec<Span> = self.aliases.iter().map(|a| a.0).collect();
        let mut rewrite = Rewrite { app: self, aliases: alias_spans.clone() };
        rewrite.visit_program(program);
        let mut count = Count { roots: &self.roots, aliases: alias_spans, references: 0 };
        count.visit_program(program);
        let complete = count.references == self.rewritten && self.roots.len() == imported;
        if !complete {
            self.escapes.push("One reference left unrewritten".into());
        }
        // An alias whose every read became an import no longer needs One.
        for (_, name, init, root) in self.aliases.clone().into_iter().rev() {
            if complete && self.roots.contains_key(&name) && !self.escaped.contains(&name) {
                self.edits.push((init, "void 0".into()));
            } else if let Some(root) = root {
                self.escaped.insert(root);
            }
        }
        let escapes = std::mem::take(&mut self.escapes);
        if self.added.is_empty() && self.aliases.is_empty() {
            return Rewritten { escapes, ..Rewritten::default() };
        }
        let Some(last_import) = program.body.iter().rev().find_map(|s| match s {
            Statement::ImportDeclaration(i) => Some(i.span.end),
            _ => None,
        }) else {
            return Rewritten { escapes, ..Rewritten::default() };
        };
        let imports: String = self
            .added
            .iter()
            .map(|(binding, alias)| {
                let what = if binding.imported == "*" { format!("* as {alias}") } else { format!("{{ {} as {alias} }}", binding.imported) };
                format!("import {what} from {};\n", serde_json::Value::from(binding.source.clone()))
            })
            .collect();
        let mut edits = std::mem::take(&mut self.edits);
        edits.push((Span::new(last_import, last_import), format!("\n{imports}")));
        edits.sort_by_key(|(span, _)| (span.start, span.end));
        let mut code = String::with_capacity(self.source.len() + imports.len());
        let mut at = 0;
        for (span, text) in edits {
            code.push_str(&self.source[at..span.start as usize]);
            code.push_str(&text);
            at = span.end as usize;
        }
        code.push_str(&self.source[at..]);
        let imports = self.added.iter().map(|(binding, _)| binding.source.clone()).collect();
        Rewritten { code: Some(code), escapes, imports }
    }

    /// The alias of a binding, made once: `__one_member_<n>`, with `_` added while the source has the name as a word.
    fn alias(&mut self, binding: &Binding) -> String {
        if let Some((_, alias)) = self.added.iter().find(|(b, _)| b == binding) {
            return alias.clone();
        }
        let mut alias = format!("__one_member_{}", self.added.len());
        while has_word(self.source, &alias) {
            alias.push('_');
        }
        self.added.push((binding.clone(), alias.clone()));
        alias
    }

    /// One's member case: a chain whose root is a root of One is rewritten, or kept with an escape.
    fn chain(&mut self, chain: &Chain, jsx: bool) -> bool {
        let Some(name) = chain.root_name.clone() else { return false };
        let Some(read) = self.roots.get(&name).cloned() else { return false };
        let Some(path) = self.one_path(chain) else { return true };
        let found = self.members.resolve_one(&path);
        let consumed = found.as_ref().map_or(0, |f| f.consumed) - count(read.base.len());
        let usable = found.filter(|f| consumed >= 1 && !(f.call && jsx));
        let Some(found) = usable else {
            self.kept(&name, format!("One.{}", path.join(".")));
            return true;
        };
        let alias = self.alias(&found.binding);
        self.rewritten += 1;
        let last = chain.spans[read.prefix.len() + usize::try_from(consumed).unwrap_or(1) - 1];
        let text = if found.call { format!("({alias}())") } else { found.suffix.iter().fold(alias, |text, name| format!("{text}.{name}")) };
        self.edits.push((Span::new(chain.root_span.start, last.end), text));
        true
    }
}

/// The member chain of an expression: non-computed reads from the root out (One's `chain`).
fn expression_chain(expression: &Expression<'_>) -> Chain {
    let mut path = Vec::new();
    let mut spans = Vec::new();
    let mut node = expression;
    loop {
        match node {
            Expression::StaticMemberExpression(m) => {
                path.push(m.property.name.to_string());
                spans.push(m.span);
                node = &m.object;
            }
            Expression::PrivateFieldExpression(m) => {
                path.push(m.field.name.to_string());
                spans.push(m.span);
                node = &m.object;
            }
            _ => break,
        }
    }
    path.reverse();
    spans.reverse();
    let root_name = match node {
        Expression::Identifier(id) => Some(id.name.to_string()),
        _ => None,
    };
    Chain { root_name, path, spans, root_span: node.span() }
}

fn jsx_chain(member: &JSXMemberExpression<'_>) -> Chain {
    let mut path = vec![member.property.name.to_string()];
    let mut spans = vec![member.span];
    let mut object = &member.object;
    let (root_name, root_span) = loop {
        match object {
            JSXMemberExpressionObject::MemberExpression(inner) => {
                path.push(inner.property.name.to_string());
                spans.push(inner.span);
                object = &inner.object;
            }
            JSXMemberExpressionObject::IdentifierReference(id) => break (Some(id.name.to_string()), id.span),
            JSXMemberExpressionObject::ThisExpression(this) => break (Some("this".to_string()), this.span),
        }
    };
    path.reverse();
    spans.reverse();
    Chain { root_name, path, spans, root_span }
}

/// Whether `source` has `word` with a word boundary on each side (JavaScript's `\b`, ASCII `\w`).
fn has_word(source: &str, word: &str) -> bool {
    let bytes = source.as_bytes();
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    source.match_indices(word).any(|(at, _)| {
        let before = at.checked_sub(1).map(|i| bytes[i]);
        let after = bytes.get(at + word.len()).copied();
        let edge_before = before.is_none_or(|b| !is_word(b)) != word.as_bytes().first().is_none_or(|&b| !is_word(b));
        let edge_after = after.is_none_or(|b| !is_word(b)) != word.as_bytes().last().is_none_or(|&b| !is_word(b));
        edge_before && edge_after
    })
}

/// One's two tests for a dynamic or re-exported `one`: `\b(require|import)\s*\(\s*["'`]one["'`]\s*\)` and
/// `export\s*(\*(\s*as\s+[\w$]+)?|\{[^}]*\bOne\b[^}]*\})\s*from\s*["']one["']`.
fn names_one_dynamically(source: &str) -> bool {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    fn ws(text: &str) -> &str {
        text.trim_start_matches(char::is_whitespace)
    }
    let call = ["require", "import"].iter().any(|keyword| {
        source.match_indices(keyword).any(|(at, _)| {
            if source[..at].chars().next_back().is_some_and(word) {
                return false;
            }
            let Some(rest) = ws(&source[at + keyword.len()..]).strip_prefix('(') else { return false };
            let rest = ws(rest);
            let mut chars = rest.chars();
            let quote = |c: Option<char>| matches!(c, Some('"' | '\'' | '`'));
            if !quote(chars.next()) {
                return false;
            }
            let Some(rest) = chars.as_str().strip_prefix("one") else { return false };
            let mut chars = rest.chars();
            quote(chars.next()) && ws(chars.as_str()).starts_with(')')
        })
    });
    let tail = |text: &str| {
        let Some(rest) = ws(text).strip_prefix("from") else { return false };
        let rest = ws(rest);
        let quote = |c: char| c == '"' || c == '\'';
        let mut chars = rest.chars();
        chars.next().is_some_and(quote) && chars.as_str().strip_prefix("one").is_some_and(|r| r.chars().next().is_some_and(quote))
    };
    let export = source.match_indices("export").any(|(at, _)| {
        let rest = ws(&source[at + "export".len()..]);
        if let Some(rest) = rest.strip_prefix('*') {
            let named = || {
                let after = ws(rest).strip_prefix("as")?;
                if !after.starts_with(char::is_whitespace) {
                    return None;
                }
                let after = ws(after);
                let end = after.find(|c: char| !(word(c) || c == '$')).unwrap_or(after.len());
                (end > 0).then(|| &after[end..])
            };
            return named().is_some_and(tail) || tail(rest);
        }
        let Some(rest) = rest.strip_prefix('{') else { return false };
        let Some(close) = rest.find('}') else { return false };
        has_word(&rest[..close], "One") && tail(&rest[close + 1..])
    });
    call || export
}

/// One's `shadows`: each binding of a root name in the module takes the name out of the roots.
struct Shadows<'r> {
    roots: &'r mut HashMap<String, Root>,
    aliases: Vec<Span>,
}

impl Shadows<'_> {
    fn pattern(&mut self, pattern: &BindingPattern<'_>) {
        match pattern {
            BindingPattern::BindingIdentifier(id) => {
                self.roots.remove(id.name.as_str());
            }
            BindingPattern::AssignmentPattern(p) => self.pattern(&p.left),
            BindingPattern::ObjectPattern(object) => {
                for property in &object.properties {
                    self.pattern(&property.value);
                }
                if let Some(rest) = &object.rest {
                    self.pattern(&rest.argument);
                }
            }
            BindingPattern::ArrayPattern(array) => {
                for element in array.elements.iter().flatten() {
                    self.pattern(element);
                }
                if let Some(rest) = &array.rest {
                    self.pattern(&rest.argument);
                }
            }
        }
    }
}

impl<'a> Visit<'a> for Shadows<'_> {
    fn visit_import_declaration(&mut self, _it: &ImportDeclaration<'a>) {}

    fn visit_variable_declarator(&mut self, it: &VariableDeclarator<'a>) {
        if !self.aliases.contains(&it.span) {
            self.pattern(&it.id);
        }
        walk::walk_variable_declarator(self, it);
    }

    fn visit_function(&mut self, it: &Function<'a>, flags: ScopeFlags) {
        if matches!(it.r#type, FunctionType::FunctionDeclaration | FunctionType::FunctionExpression) {
            if let Some(id) = &it.id {
                self.roots.remove(id.name.as_str());
            }
            for param in &it.params.items {
                self.pattern(&param.pattern);
            }
            if let Some(rest) = &it.params.rest {
                self.pattern(&rest.rest.argument);
            }
        }
        walk::walk_function(self, it, flags);
    }

    fn visit_arrow_function_expression(&mut self, it: &oxc::ast::ast::ArrowFunctionExpression<'a>) {
        for param in &it.params.items {
            self.pattern(&param.pattern);
        }
        if let Some(rest) = &it.params.rest {
            self.pattern(&rest.rest.argument);
        }
        walk::walk_arrow_function_expression(self, it);
    }

    fn visit_class(&mut self, it: &Class<'a>) {
        if matches!(it.r#type, ClassType::ClassDeclaration | ClassType::ClassExpression)
            && let Some(id) = &it.id
        {
            self.roots.remove(id.name.as_str());
        }
        walk::walk_class(self, it);
    }

    fn visit_catch_clause(&mut self, it: &CatchClause<'a>) {
        if let Some(param) = &it.param {
            self.pattern(&param.pattern);
        }
        walk::walk_catch_clause(self, it);
    }

    fn visit_ts_type_annotation(&mut self, _it: &TSTypeAnnotation<'a>) {}

    fn visit_ts_type_parameter_declaration(&mut self, _it: &TSTypeParameterDeclaration<'a>) {}

    fn visit_ts_type_parameter_instantiation(&mut self, _it: &TSTypeParameterInstantiation<'a>) {}
}

/// One's rewrite walk (`visit`).
struct Rewrite<'x, 'm, 's> {
    app: &'x mut App<'m, 's>,
    aliases: Vec<Span>,
}

impl Rewrite<'_, '_, '_> {
    fn identifier(&mut self, name: &str, start: u32) {
        if self.app.roots.contains_key(name) {
            let at = self.app.position(start);
            self.app.kept(name, format!("One read at {at}"));
        }
    }

    /// An assignment, update or delete: a target whose root is a root of One is a write; the target is not read.
    fn written(&mut self, root: Option<&str>, start: u32) {
        if let Some(name) = root
            && self.app.roots.contains_key(name)
        {
            let at = self.app.position(start);
            self.app.kept(name, format!("One written at {at}"));
        }
    }
}

/// The root of an assignment target (One's `rootOf`): through member reads to the first other node, when it is an
/// identifier.
fn target_root<'a>(target: &'a AssignmentTarget<'_>) -> Option<&'a str> {
    match target {
        AssignmentTarget::AssignmentTargetIdentifier(id) => Some(id.name.as_str()),
        other => other.as_member_expression().and_then(|m| expression_root(m.object())),
    }
}

fn expression_root<'a>(mut expression: &'a Expression<'_>) -> Option<&'a str> {
    loop {
        match expression {
            Expression::Identifier(id) => return Some(id.name.as_str()),
            other => expression = other.as_member_expression()?.object(),
        }
    }
}

/// A length as a count of One's `consumed` arithmetic (which can be below zero).
fn count(length: usize) -> i64 {
    i64::try_from(length).unwrap_or(i64::MAX)
}

impl<'a> Visit<'a> for Rewrite<'_, '_, '_> {
    fn visit_import_declaration(&mut self, _it: &ImportDeclaration<'a>) {}

    fn visit_variable_declarator(&mut self, it: &VariableDeclarator<'a>) {
        if !self.aliases.contains(&it.span) {
            walk::walk_variable_declarator(self, it);
        }
    }

    // One's `typeOnly`: a node with `declare`, a type alias, an interface, a declared function, a type.
    fn visit_variable_declaration(&mut self, it: &VariableDeclaration<'a>) {
        if !it.declare {
            walk::walk_variable_declaration(self, it);
        }
    }

    fn visit_class(&mut self, it: &Class<'a>) {
        if !it.declare {
            walk::walk_class(self, it);
        }
    }

    fn visit_ts_namespace_declaration(&mut self, it: &TSNamespaceDeclaration<'a>) {
        if !it.declare {
            walk::walk_ts_namespace_declaration(self, it);
        }
    }

    fn visit_ts_external_module_declaration(&mut self, it: &TSExternalModuleDeclaration<'a>) {
        if !it.declare {
            walk::walk_ts_external_module_declaration(self, it);
        }
    }

    fn visit_ts_global_declaration(&mut self, it: &TSGlobalDeclaration<'a>) {
        if !it.declare {
            walk::walk_ts_global_declaration(self, it);
        }
    }

    // One's property case: a key that is not computed is not read.
    fn visit_binding_property(&mut self, it: &BindingProperty<'a>) {
        if it.computed {
            walk::walk_binding_property(self, it);
        } else {
            self.visit_binding_pattern(&it.value);
        }
    }

    fn visit_assignment_target_property_property(&mut self, it: &AssignmentTargetPropertyProperty<'a>) {
        if it.computed {
            walk::walk_assignment_target_property_property(self, it);
        } else {
            self.visit_assignment_target_maybe_default(&it.binding);
        }
    }

    fn visit_ts_type_alias_declaration(&mut self, _it: &TSTypeAliasDeclaration<'a>) {}

    fn visit_ts_interface_declaration(&mut self, _it: &TSInterfaceDeclaration<'a>) {}

    fn visit_function(&mut self, it: &Function<'a>, flags: ScopeFlags) {
        if it.r#type != FunctionType::TSDeclareFunction {
            walk::walk_function(self, it, flags);
        }
    }

    fn visit_identifier_reference(&mut self, it: &IdentifierReference<'a>) {
        self.identifier(&it.name, it.span.start);
    }

    fn visit_binding_identifier(&mut self, it: &oxc::ast::ast::BindingIdentifier<'a>) {
        self.identifier(&it.name, it.span.start);
    }

    fn visit_identifier_name(&mut self, it: &IdentifierName<'a>) {
        self.identifier(&it.name, it.span.start);
    }

    fn visit_label_identifier(&mut self, it: &LabelIdentifier<'a>) {
        self.identifier(&it.name, it.span.start);
    }

    fn visit_import_meta(&mut self, it: &ImportMeta) {
        self.identifier("import", it.span.start);
        self.identifier("meta", it.span.start + 7);
    }

    fn visit_new_target(&mut self, it: &NewTarget) {
        self.identifier("new", it.span.start);
        self.identifier("target", it.span.start + 4);
    }

    fn visit_ts_index_signature_name(&mut self, it: &TSIndexSignatureName<'a>) {
        self.identifier(&it.name, it.span.start);
    }

    fn visit_export_specifier(&mut self, it: &ExportSpecifier<'a>) {
        for name in [&it.local, &it.exported] {
            if !matches!(name, ModuleExportName::StringLiteral(_)) {
                self.identifier(&export_name(name), name.span().start);
            }
        }
    }

    fn visit_object_property(&mut self, it: &ObjectProperty<'a>) {
        if it.computed {
            walk::walk_object_property(self, it);
        } else {
            self.visit_expression(&it.value);
        }
    }

    fn visit_method_definition(&mut self, it: &MethodDefinition<'a>) {
        if it.computed {
            walk::walk_method_definition(self, it);
        } else if it.r#type == MethodDefinitionType::TSAbstractMethodDefinition {
            // ESTree gives it another type, which One walks as any node.
            walk::walk_method_definition(self, it);
        } else {
            self.visit_function(&it.value, ScopeFlags::Function);
        }
    }

    fn visit_property_definition(&mut self, it: &PropertyDefinition<'a>) {
        if it.declare {
            return;
        }
        if it.computed || it.r#type == PropertyDefinitionType::TSAbstractPropertyDefinition {
            walk::walk_property_definition(self, it);
        } else if let Some(value) = &it.value {
            self.visit_expression(value);
        }
    }

    fn visit_accessor_property(&mut self, it: &AccessorProperty<'a>) {
        walk::walk_accessor_property(self, it);
    }

    fn visit_assignment_expression(&mut self, it: &AssignmentExpression<'a>) {
        self.written(target_root(&it.left), it.span.start);
        self.visit_expression(&it.right);
    }

    fn visit_update_expression(&mut self, it: &UpdateExpression<'a>) {
        let root = match &it.argument {
            SimpleAssignmentTarget::AssignmentTargetIdentifier(id) => Some(id.name.as_str()),
            other => other.as_member_expression().and_then(|m| expression_root(m.object())),
        };
        self.written(root, it.span.start);
    }

    fn visit_unary_expression(&mut self, it: &UnaryExpression<'a>) {
        if it.operator == UnaryOperator::Delete {
            self.written(expression_root(&it.argument), it.span.start);
        } else {
            walk::walk_unary_expression(self, it);
        }
    }

    fn visit_static_member_expression(&mut self, it: &StaticMemberExpression<'a>) {
        let chain = static_chain(it);
        if !self.app.chain(&chain, false) {
            let root = static_root(&it.object);
            self.visit_expression(root);
        }
    }

    fn visit_private_field_expression(&mut self, it: &PrivateFieldExpression<'a>) {
        self.visit_expression(&it.object);
    }

    fn visit_computed_member_expression(&mut self, it: &ComputedMemberExpression<'a>) {
        walk::walk_computed_member_expression(self, it);
    }

    fn visit_jsx_opening_element(&mut self, it: &JSXOpeningElement<'a>) {
        self.jsx_name(&it.name);
        for attribute in &it.attributes {
            self.visit_jsx_attribute_item(attribute);
        }
    }

    fn visit_jsx_closing_element(&mut self, it: &JSXClosingElement<'a>) {
        self.jsx_name(&it.name);
    }

    fn visit_ts_type_annotation(&mut self, _it: &TSTypeAnnotation<'a>) {}

    fn visit_ts_type_parameter_declaration(&mut self, _it: &TSTypeParameterDeclaration<'a>) {}

    fn visit_ts_type_parameter_instantiation(&mut self, _it: &TSTypeParameterInstantiation<'a>) {}

    fn visit_ts_type(&mut self, _it: &TSType<'a>) {}

    // ESTree gives a plain parameter its decorators on the identifier, which One's walk does not read; a parameter
    // property, a default value and a pattern have their decorators on a node that One walks.
    fn visit_formal_parameter(&mut self, it: &FormalParameter<'a>) {
        if reads_parameter_decorators(it) {
            self.visit_decorators(&it.decorators);
        }
        self.visit_binding_pattern(&it.pattern);
        if let Some(initializer) = &it.initializer {
            self.visit_expression(initializer);
        }
    }

    fn visit_formal_parameter_rest(&mut self, it: &FormalParameterRest<'a>) {
        walk::walk_formal_parameter_rest(self, it);
    }
}

impl Rewrite<'_, '_, '_> {
    fn jsx_name(&mut self, name: &JSXElementName<'_>) {
        if let JSXElementName::MemberExpression(member) = name {
            let chain = jsx_chain(member);
            // A JSX root is a JSXIdentifier, which this walk does not count as a read.
            self.app.chain(&chain, true);
        }
    }
}

/// Whether One's walk reads the decorators of a parameter: ESTree puts those of a plain parameter (an identifier with
/// no default value, not a parameter property) on the identifier, which One does not walk.
fn reads_parameter_decorators(it: &FormalParameter<'_>) -> bool {
    let property = it.accessibility.is_some() || it.readonly || it.r#override;
    let plain = matches!(it.pattern, BindingPattern::BindingIdentifier(_)) && it.initializer.is_none();
    property || !plain
}

/// The chain of a static member read, from its root out.
fn static_chain(member: &StaticMemberExpression<'_>) -> Chain {
    let mut path = vec![member.property.name.to_string()];
    let mut spans = vec![member.span];
    let mut node = &member.object;
    while let Expression::StaticMemberExpression(m) = node {
        path.push(m.property.name.to_string());
        spans.push(m.span);
        node = &m.object;
    }
    path.reverse();
    spans.reverse();
    let root_name = match node {
        Expression::Identifier(id) => Some(id.name.to_string()),
        _ => None,
    };
    Chain { root_name, path, spans, root_span: node.span() }
}

fn static_root<'b, 'a>(mut expression: &'b Expression<'a>) -> &'b Expression<'a> {
    while let Expression::StaticMemberExpression(m) = expression {
        expression = &m.object;
    }
    expression
}

/// One's `count`: each reference to a root that is left.
struct Count<'r> {
    roots: &'r HashMap<String, Root>,
    aliases: Vec<Span>,
    references: usize,
}

impl Count<'_> {
    fn name(&mut self, name: &str) {
        if self.roots.contains_key(name) {
            self.references += 1;
        }
    }
}

impl<'a> Visit<'a> for Count<'_> {
    fn visit_import_declaration(&mut self, _it: &ImportDeclaration<'a>) {}

    fn visit_variable_declarator(&mut self, it: &VariableDeclarator<'a>) {
        if !self.aliases.contains(&it.span) {
            walk::walk_variable_declarator(self, it);
        }
    }

    fn visit_variable_declaration(&mut self, it: &VariableDeclaration<'a>) {
        if !it.declare {
            walk::walk_variable_declaration(self, it);
        }
    }

    fn visit_class(&mut self, it: &Class<'a>) {
        if !it.declare {
            walk::walk_class(self, it);
        }
    }

    fn visit_ts_namespace_declaration(&mut self, it: &TSNamespaceDeclaration<'a>) {
        if !it.declare {
            walk::walk_ts_namespace_declaration(self, it);
        }
    }

    fn visit_ts_external_module_declaration(&mut self, it: &TSExternalModuleDeclaration<'a>) {
        if !it.declare {
            walk::walk_ts_external_module_declaration(self, it);
        }
    }

    fn visit_ts_global_declaration(&mut self, it: &TSGlobalDeclaration<'a>) {
        if !it.declare {
            walk::walk_ts_global_declaration(self, it);
        }
    }

    fn visit_ts_type_alias_declaration(&mut self, _it: &TSTypeAliasDeclaration<'a>) {}

    fn visit_ts_interface_declaration(&mut self, _it: &TSInterfaceDeclaration<'a>) {}

    fn visit_function(&mut self, it: &Function<'a>, flags: ScopeFlags) {
        if it.r#type != FunctionType::TSDeclareFunction {
            walk::walk_function(self, it, flags);
        }
    }

    // The decorators that One's walk does not read are not counted either (see `Rewrite::visit_formal_parameter`).
    fn visit_formal_parameter(&mut self, it: &FormalParameter<'a>) {
        if reads_parameter_decorators(it) {
            self.visit_decorators(&it.decorators);
        }
        self.visit_binding_pattern(&it.pattern);
        if let Some(type_annotation) = &it.type_annotation {
            self.visit_ts_type_annotation(type_annotation);
        }
        if let Some(initializer) = &it.initializer {
            self.visit_expression(initializer);
        }
    }

    fn visit_identifier_reference(&mut self, it: &IdentifierReference<'a>) {
        self.name(&it.name);
    }

    fn visit_binding_identifier(&mut self, it: &oxc::ast::ast::BindingIdentifier<'a>) {
        self.name(&it.name);
    }

    fn visit_identifier_name(&mut self, it: &IdentifierName<'a>) {
        self.name(&it.name);
    }

    fn visit_jsx_identifier(&mut self, it: &JSXIdentifier<'a>) {
        self.name(&it.name);
    }

    fn visit_import_meta(&mut self, _it: &ImportMeta) {
        self.name("import");
        self.name("meta");
    }

    fn visit_new_target(&mut self, _it: &NewTarget) {
        self.name("new");
        self.name("target");
    }

    fn visit_ts_index_signature_name(&mut self, it: &TSIndexSignatureName<'a>) {
        self.name(&it.name);
    }

    // Labels are not counted.
    fn visit_labeled_statement(&mut self, it: &LabeledStatement<'a>) {
        self.visit_statement(&it.body);
    }

    fn visit_break_statement(&mut self, _it: &BreakStatement<'a>) {}

    fn visit_continue_statement(&mut self, _it: &ContinueStatement<'a>) {}

    fn visit_export_specifier(&mut self, it: &ExportSpecifier<'a>) {
        if !matches!(it.local, ModuleExportName::StringLiteral(_)) {
            self.name(&export_name(&it.local));
        }
    }

    fn visit_static_member_expression(&mut self, it: &StaticMemberExpression<'a>) {
        self.visit_expression(&it.object);
    }

    fn visit_private_field_expression(&mut self, it: &PrivateFieldExpression<'a>) {
        self.visit_expression(&it.object);
    }

    fn visit_jsx_member_expression(&mut self, it: &JSXMemberExpression<'a>) {
        match &it.object {
            JSXMemberExpressionObject::IdentifierReference(id) => self.name(&id.name),
            JSXMemberExpressionObject::MemberExpression(inner) => self.visit_jsx_member_expression(inner),
            JSXMemberExpressionObject::ThisExpression(_) => self.name("this"),
        }
    }

    fn visit_jsx_element_name(&mut self, it: &JSXElementName<'a>) {
        match it {
            JSXElementName::Identifier(id) => self.name(&id.name),
            JSXElementName::IdentifierReference(id) => self.name(&id.name),
            JSXElementName::MemberExpression(member) => self.visit_jsx_member_expression(member),
            JSXElementName::NamespacedName(_) => {}
            JSXElementName::ThisExpression(_) => self.name("this"),
        }
    }

    fn visit_jsx_attribute(&mut self, it: &oxc::ast::ast::JSXAttribute<'a>) {
        if let Some(value) = &it.value {
            self.visit_jsx_attribute_value(value);
        }
    }

    fn visit_object_property(&mut self, it: &ObjectProperty<'a>) {
        if it.computed {
            walk::walk_object_property(self, it);
        } else {
            self.visit_expression(&it.value);
        }
    }

    fn visit_binding_property(&mut self, it: &BindingProperty<'a>) {
        if it.computed {
            walk::walk_binding_property(self, it);
        } else {
            self.visit_binding_pattern(&it.value);
        }
    }

    fn visit_assignment_target_property_property(&mut self, it: &AssignmentTargetPropertyProperty<'a>) {
        if it.computed {
            walk::walk_assignment_target_property_property(self, it);
        } else {
            self.visit_assignment_target_maybe_default(&it.binding);
        }
    }

    fn visit_method_definition(&mut self, it: &MethodDefinition<'a>) {
        if it.computed || it.r#type == MethodDefinitionType::TSAbstractMethodDefinition {
            walk::walk_method_definition(self, it);
        } else {
            self.visit_function(&it.value, ScopeFlags::Function);
        }
    }

    fn visit_property_definition(&mut self, it: &PropertyDefinition<'a>) {
        if it.declare {
            return;
        }
        if it.computed || it.r#type == PropertyDefinitionType::TSAbstractPropertyDefinition {
            walk::walk_property_definition(self, it);
        } else if let Some(value) = &it.value {
            self.visit_expression(value);
        }
    }

    fn visit_ts_type_annotation(&mut self, _it: &TSTypeAnnotation<'a>) {}

    fn visit_ts_type_parameter_declaration(&mut self, _it: &TSTypeParameterDeclaration<'a>) {}

    fn visit_ts_type_parameter_instantiation(&mut self, _it: &TSTypeParameterInstantiation<'a>) {}

    fn visit_ts_type(&mut self, _it: &TSType<'a>) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ones_tests_for_a_dynamic_or_re_exported_one() {
        for code in [
            "require('one')",
            "import ( \"one\" )",
            "x.require(`one`)",
            "export * from 'one'",
            "export*as o from \"one\"",
            "export { One } from 'one'",
            "export { a, One as B } from 'one'",
        ] {
            assert!(names_one_dynamically(code), "{code}");
        }
        for code in
            ["requires('one')", "require('one/native')", "export { Ones } from 'one'", "export * from 'one/x'", "export * from `one`"]
        {
            assert!(!names_one_dynamically(code), "{code}");
        }
    }

    #[test]
    fn a_word_boundary_is_that_of_javascript() {
        assert!(has_word("const __one_member_0 = 1", "__one_member_0"));
        assert!(has_word("__one_member_0$", "__one_member_0"));
        assert!(!has_word("__one_member_01", "__one_member_0"));
        assert!(!has_word("x__one_member_0", "__one_member_0"));
    }
}
