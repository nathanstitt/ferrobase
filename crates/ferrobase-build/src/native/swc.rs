//! The SWC passes of the native build: the view-config codegen (the work of
//! `@react-native/babel-plugin-codegen`), the Flow strip (React Native ships Flow source), the
//! Reanimated worklets transform, and the lowering of block scoping (Hermes gives a loop one binding
//! for all its turns).
//!
//! Each pass parses the text, runs its transform and prints the result. SWC reports through a
//! thread-local handler; here it prints nothing, and the first error that it records fails the pass
//! with its message and place. A parse error, also one that the parser recovered from, is a
//! [`BuildError::NativeTransform`] that names the step and the file.
use std::sync::{Arc, Mutex, PoisonError};

use swc_common::{
    BytePos, DUMMY_SP, FileName, GLOBALS, Globals, Mark, SourceMap, Span, SyntaxContext,
    errors::{DiagnosticBuilder, HANDLER, Handler},
    sync::Lrc,
};
use swc_ecma_ast::{
    AssignExpr, AssignTarget, CallExpr, Callee, ClassDecl, ClassExpr, Decl, DefaultDecl, EsVersion, Expr, ExprStmt, FnDecl, FnExpr,
    Function, FunctionBody, Ident, IdentName, MemberExpr, MemberProp, MetaPropExpr, MetaPropKind, ModuleDecl, ModuleItem, NamedExport,
    ObjectLit, ParenExpr, Pass, Program, Script, SimpleAssignTarget, Stmt,
};
use swc_ecma_codegen::{Emitter, text_writer::JsWriter};
use swc_ecma_parser::{EsSyntax, FlowSyntax, Syntax, TsSyntax, parse_file_as_module, parse_file_as_program};
use swc_ecma_transforms_base::{
    fixer::fixer,
    helpers::{HELPERS, Helpers, inject_helpers},
    hygiene::hygiene,
    resolver,
};
use swc_ecma_visit::{VisitMut, VisitMutWith};

use crate::error::BuildError;
use crate::react_compiler::{Insertion, Insertions};

/// The step names of [`BuildError::NativeTransform`].
const CODEGEN: &str = "codegen";
const FLOW_STRIP: &str = "flow-strip";
const BLOCK_SCOPING: &str = "block-scoping";
const WORKLETS: &str = "worklets";
const WORKLET_DIRECTIVES: &str = "worklet-directives";

/// The name of the final chunk in an error of the block-scoping step.
const BUNDLE_NAME: &str = "bundle.js";

/// Where a span starts, as `line L, column C` (both from 1).
fn place(cm: &SourceMap, span: Span) -> String {
    if span.lo == BytePos(0) && span.hi == BytePos(0) {
        return String::new();
    }
    let at = cm.lookup_char_pos(span.lo);
    format!("line {}, column {}: ", at.line, at.col_display + 1)
}

/// The errors that SWC's handler receives, each with its place, in place of text on stderr.
#[derive(Clone, Default)]
struct Collected(Arc<Mutex<Vec<(Span, String)>>>);

impl swc_common::errors::Emitter for Collected {
    fn emit(&mut self, diagnostic: &mut DiagnosticBuilder<'_>) {
        if diagnostic.is_error() {
            let span = diagnostic.span.primary_span().unwrap_or_default();
            self.0.lock().unwrap_or_else(PoisonError::into_inner).push((span, diagnostic.message()));
        }
    }
}

/// How a pass reads the text: as a script or a module, as the text shows (most passes), or always as a
/// module, as Babel reads a spec for the codegen plugin.
#[derive(Clone, Copy)]
enum Read {
    Program,
    Module,
}

/// Parses `code`, runs `pass` between SWC's resolver and its hygiene and fixer passes, and prints the program.
///
/// `file` is the file as the app shows it (`crate::sources::display`); it names the file in an error.
fn run(
    step: &'static str,
    file: &str,
    code: &str,
    syntax: Syntax,
    minify: bool,
    pass: impl FnOnce(Lrc<SourceMap>, Mark, Mark) -> Box<dyn Pass>,
) -> Result<String, BuildError> {
    transform(step, file, code, syntax, Read::Program, minify, |cm, program| {
        let unresolved = Mark::new();
        let top_level = Mark::new();
        resolver(unresolved, top_level, matches!(syntax, Syntax::Flow(_))).process(program);
        pass(cm, unresolved, top_level).process(program);
        inject_helpers(unresolved).process(program);
        hygiene().process(program);
        fixer(None).process(program);
        Ok(())
    })
}

/// Parses `code`, runs `work` on the program, and prints it. An `Err` of `work` is the reason of the error.
fn transform(
    step: &'static str,
    file: &str,
    code: &str,
    syntax: Syntax,
    read: Read,
    minify: bool,
    work: impl FnOnce(Lrc<SourceMap>, &mut Program) -> Result<(), String>,
) -> Result<String, BuildError> {
    let failed = |reason: String| BuildError::NativeTransform { step, file: file.to_string(), reason };
    // SWC's parser and passes read thread-local state (marks, the error handler, the helpers), so all
    // the work runs inside the three scopes.
    GLOBALS.set(&Globals::new(), || {
        let cm: Lrc<SourceMap> = Lrc::default();
        let collected = Collected::default();
        let handler = Handler::with_emitter(true, false, Box::new(collected.clone()));
        let helpers = Helpers::new(false);
        HANDLER.set(&handler, || {
            HELPERS.set(&helpers, || {
                let source = cm.new_source_file(FileName::Custom(file.to_string()).into(), code.to_string());
                let mut recovered = Vec::new();
                let parsed = match read {
                    Read::Program => parse_file_as_program(&source, syntax, EsVersion::latest(), None, &mut recovered),
                    Read::Module => parse_file_as_module(&source, syntax, EsVersion::latest(), None, &mut recovered).map(Program::Module),
                };
                let mut program = parsed.map_err(|e| failed(format!("{}{}", place(&cm, swc_common::Spanned::span(&e)), e.kind().msg())))?;
                if let Some(e) = recovered.first() {
                    return Err(failed(format!("{}{}", place(&cm, swc_common::Spanned::span(e)), e.kind().msg())));
                }
                work(cm.clone(), &mut program).map_err(failed)?;
                if handler.has_errors() {
                    let errors = collected.0.lock().unwrap_or_else(PoisonError::into_inner);
                    let reason = errors.first().map_or_else(
                        || "the transform reported an error".to_string(),
                        |(span, message)| format!("{}{message}", place(&cm, *span)),
                    );
                    return Err(failed(reason));
                }
                let mut out = Vec::new();
                {
                    let mut emitter = Emitter {
                        cfg: swc_ecma_codegen::Config::default().with_minify(minify),
                        cm: cm.clone(),
                        comments: None,
                        wr: JsWriter::new(cm.clone(), "\n", &mut out, None),
                    };
                    emitter.emit_program(&program).map_err(|e| failed(format!("cannot print the result: {e}")))?;
                }
                String::from_utf8(out).map_err(|e| failed(format!("the result is not UTF-8: {e}")))
            })
        })
    })
}

/// The extension of a script as One's codegen filter takes it (`\.[cm]?[jt]sx?$`), without the dot.
fn script_extension(path: &str) -> Option<&str> {
    let (_, ext) = path.rsplit_once('.')?;
    let rest = ext.strip_prefix(['c', 'm']).unwrap_or(ext);
    let rest = rest.strip_prefix(['j', 't'])?;
    matches!(rest, "s" | "sx").then_some(ext)
}

/// Whether a module is a component spec for the view-config codegen, by One's test
/// (`@vxrn/compiler`'s `isReactNativeCodegenSpec` behind the filter `\.[cm]?[jt]sx?$`): a script whose
/// path matches `NativeComponent\.[cm]?[jt]sx?$` or has a `spec` or `specs` directory, and whose code
/// matches `codegenNativeComponent\s*[<(]`. Babel's preset takes any file with the name in it, so a
/// spec with another file name gets codegen from Metro but not here.
pub(crate) fn is_codegen_spec(id: &str, code: &str) -> bool {
    let path = id.split_once('?').map_or(id, |(path, _)| path).replace('\\', "/");
    let Some(ext) = script_extension(&path) else { return false };
    let named = path[..path.len() - ext.len() - 1].ends_with("NativeComponent");
    let in_spec_dir = path.contains("/spec/") || path.contains("/specs/");
    (named || in_spec_dir) && has_codegen_call(code)
}

/// `codegenNativeComponent\s*[<(]`: the name, any white space (line breaks too), then `<` or `(`.
fn has_codegen_call(code: &str) -> bool {
    const NAME: &str = "codegenNativeComponent";
    code.match_indices(NAME)
        .any(|(at, _)| code[at + NAME.len()..].trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}').starts_with(['<', '(']))
}

/// Whether a spec is TypeScript (`.ts`, `.tsx`, `.mts`, `.cts`); every other spec is Flow (React
/// Native's own specs, and the form that Babel's preset reads a `.js` file in).
fn spec_is_typescript(id: &str) -> bool {
    script_extension(id).is_some_and(|ext| ext.contains('t'))
}

/// The syntax of a spec, by [`spec_is_typescript`].
fn spec_syntax(id: &str) -> Syntax {
    if spec_is_typescript(id) { Syntax::Typescript(TsSyntax { tsx: id.ends_with('x'), ..Default::default() }) } else { flow_syntax() }
}

/// Whether the native build gives a spec the codegen and the Flow strip in one pass: a spec whose
/// syntax is Flow, with or without a `@flow` comment (Metro builds both).
pub(crate) fn is_flow_spec(id: &str) -> bool {
    !spec_is_typescript(id)
}

/// Replaces the default export `codegenNativeComponent<Props>(…)` of a spec with its static view config
/// (`NativeComponentRegistry.get(…)`), as `@react-native/babel-plugin-codegen` does, with the Rust port
/// `swc_react_native_codegen`. Types stay in the output: the Flow strip, or Rolldown for TypeScript,
/// removes them afterwards. The file is read as a module, as Babel reads it.
///
/// # Errors
///
/// A [`BuildError::NativeTransform`] with the step `codegen` when `code` does not parse, or the spec
/// has no view config (React Native's generator fails on it too).
pub(crate) fn codegen(id: &str, code: &str) -> Result<String, BuildError> {
    transform(CODEGEN, id, code, spec_syntax(id), Read::Module, false, |cm, program| generate_view_config(id, cm, program))
}

/// [`codegen`] and the Flow strip in one pass, for a Flow spec. SWC prints Flow types in a form that
/// its Flow parser does not always read again (an inexact object type `{...}` becomes a member
/// `__flow_spread;` with no type, as in React Native's `codegenNativeComponent.js`), so the codegen's
/// output is never parsed a second time.
///
/// # Errors
///
/// As [`codegen`].
pub(crate) fn codegen_and_strip_flow(id: &str, code: &str) -> Result<String, BuildError> {
    transform(CODEGEN, id, code, flow_syntax(), Read::Module, false, |cm, program| {
        generate_view_config(id, cm, program)?;
        let unresolved = Mark::new();
        let top_level = Mark::new();
        resolver(unresolved, top_level, true).process(program);
        strip_flow_types(unresolved, top_level).process(program);
        inject_helpers(unresolved).process(program);
        hygiene().process(program);
        fixer(None).process(program);
        Ok(())
    })
}

/// Runs `swc_react_native_codegen`'s visitor on a parsed spec. The crate picks its schema parser by the
/// name's extension and knows only `.js`, `.ts` and `.tsx`, so it gets the name with the extension of
/// the spec's syntax: `.mjs`, `.cjs` and `.jsx` as `.js`, `.mts` and `.cts` as `.ts` (React Native's
/// Babel plugin reads a name that ends in `js` as Flow and one that ends in `ts` as TypeScript).
fn generate_view_config(id: &str, cm: Lrc<SourceMap>, program: &mut Program) -> Result<(), String> {
    let stem = script_extension(id).map_or(id, |ext| &id[..id.len() - ext.len() - 1]);
    let ext = match (spec_is_typescript(id), id.ends_with('x')) {
        (true, true) => "tsx",
        (true, false) => "ts",
        (false, _) => "js",
    };
    let options = swc_react_native_codegen::CodegenOptions { filename: format!("{stem}.{ext}") };
    let mut visitor = swc_react_native_codegen::CodegenVisitor::new(cm, options);
    program.visit_mut_with(&mut visitor);
    visitor.into_result().map_err(|e| format!("{e:#}"))
}

/// Parses a spec as [`codegen`] does and prints it with the same printer, with no transform: the two
/// outputs that the codegen test compares go through it.
///
/// # Errors
///
/// A [`BuildError::NativeTransform`] with the step `codegen` when `code` does not parse.
pub(crate) fn reprint(id: &str, code: &str) -> Result<String, BuildError> {
    transform(CODEGEN, id, code, spec_syntax(id), Read::Module, false, |_, _| Ok(()))
}

/// Whether the native build strips Flow types from a module: a `.js` or `.jsx` file of React Native
/// (`react-native`, `@react-native/*`), which ship Flow source, or one that has a `@flow` comment.
pub(crate) fn needs_flow_strip(id: &str, code: &str) -> bool {
    let id = id.replace('\\', "/");
    let is_js = id.ends_with(".js") || id.ends_with(".jsx");
    let in_react_native = id.contains("/node_modules/react-native/") || id.contains("/node_modules/@react-native/");
    is_js && (in_react_native || code.contains("@flow"))
}

/// Removes Flow types, with Flow's match and component syntax. JSX stays; Rolldown transforms it afterwards.
///
/// # Errors
///
/// A [`BuildError::NativeTransform`] with the step `flow-strip` when `code` does not parse.
pub(crate) fn strip_flow(id: &str, code: &str) -> Result<String, BuildError> {
    run(FLOW_STRIP, id, code, flow_syntax(), false, |_, unresolved, top_level| Box::new(strip_flow_types(unresolved, top_level)))
}

/// The import and export-from sources that stay after [`strip_flow`]'s pass, in order: what the Babel comparison of
/// the tests reads (the printers of Babel and SWC differ, the sources do not).
///
/// # Errors
///
/// As [`strip_flow`].
pub(crate) fn flow_strip_sources(id: &str, code: &str) -> Result<Vec<String>, BuildError> {
    use swc_ecma_ast::{ModuleDecl, ModuleItem};
    let mut sources = Vec::new();
    transform(FLOW_STRIP, id, code, flow_syntax(), Read::Program, false, |_, program| {
        let unresolved = Mark::new();
        let top_level = Mark::new();
        resolver(unresolved, top_level, true).process(program);
        strip_flow_types(unresolved, top_level).process(program);
        let Program::Module(module) = program else { return Ok(()) };
        for item in &module.body {
            let source = match item {
                ModuleItem::ModuleDecl(ModuleDecl::Import(import)) => Some(&import.src),
                ModuleItem::ModuleDecl(ModuleDecl::ExportAll(export)) => Some(&export.src),
                ModuleItem::ModuleDecl(ModuleDecl::ExportNamed(export)) => export.src.as_ref(),
                _ => None,
            };
            sources.extend(source.map(|s| s.value.to_string_lossy().into_owned()));
        }
        Ok(())
    })?;
    Ok(sources)
}

/// The Flow strip of Metro's Babel (`@babel/plugin-transform-flow-strip-types`): an import goes only when it is
/// `import type` / `import typeof`, or when each of its names is a type import. A value import stays when the file
/// uses its names in types only, so the imported module runs as under Metro (React Native's `ScrollView.js` imports
/// `View` for a type). SWC's type strip alone would drop such an import, as TypeScript does.
fn strip_flow_types(unresolved: Mark, top_level: Mark) -> impl Pass {
    let config = swc_ecma_transforms_typescript::Config { no_empty_export: true, verbatim_module_syntax: true, ..Default::default() };
    (swc_ecma_visit::visit_mut_pass(BabelFlowImports), swc_ecma_transforms_typescript::typescript(config, unresolved, top_level))
}

/// Removes the imports that Babel's Flow strip removes (its `ImportDeclaration` visitor and `Flow` node removal).
struct BabelFlowImports;

impl swc_ecma_visit::VisitMut for BabelFlowImports {
    fn visit_mut_module_items(&mut self, items: &mut Vec<swc_ecma_ast::ModuleItem>) {
        use swc_ecma_ast::{ImportSpecifier, ModuleDecl, ModuleItem};
        items.retain(|item| {
            let ModuleItem::ModuleDecl(ModuleDecl::Import(import)) = item else { return true };
            let all_types = !import.specifiers.is_empty()
                && import.specifiers.iter().all(|s| matches!(s, ImportSpecifier::Named(named) if named.is_type_only));
            !import.type_only && !all_types
        });
    }
}

/// Flow with JSX and Flow's enum, component and match syntax.
fn flow_syntax() -> Syntax {
    Syntax::Flow(FlowSyntax { jsx: true, all: true, enums: true, components: true, pattern_matching: true, ..Default::default() })
}

/// SWC's type strip. `no_empty_export`: SWC otherwise adds `export {}` when it removes the last type
/// import, and that turns a CommonJS file (react-native/index.js) into an ES module.
fn strip_types(unresolved: Mark, top_level: Mark) -> impl Pass {
    let config = swc_ecma_transforms_typescript::Config { no_empty_export: true, ..Default::default() };
    swc_ecma_transforms_typescript::typescript(config, unresolved, top_level)
}

/// Whether the native build runs the worklets transform on a module: a script of the app, or of
/// `react-native-reanimated` or `react-native-worklets` (they ship source that the transform must
/// see), that names worklets or one of the two packages. Other packages ship transformed code.
pub(crate) fn needs_worklets(id: &str, code: &str) -> bool {
    let id = id.replace('\\', "/");
    let is_source = [".ts", ".tsx", ".js", ".jsx"].iter().any(|ext| id.ends_with(ext));
    let in_other_package = id.contains("/node_modules/")
        && !id.contains("/node_modules/react-native-reanimated/")
        && !id.contains("/node_modules/react-native-worklets/");
    is_source
        && !in_other_package
        && (code.contains("worklet") || code.contains("react-native-reanimated") || code.contains("react-native-worklets"))
}

/// Runs the Reanimated worklets transform (`swc_react_native_worklets`, a Rust port of the official
/// plugin) in release mode. `plugin_version` is the version of the installed `react-native-worklets`.
/// A TypeScript file loses its types first: the transform stops at a TypeScript node. JSX stays.
///
/// # Errors
///
/// A [`BuildError::NativeTransform`] with the step `worklets` when `code` does not parse or the
/// transform reports an error.
pub(crate) fn worklets(id: &str, code: &str, plugin_version: &str) -> Result<String, BuildError> {
    use swc_react_native_worklets::{CommonOptions, Options, WorkletsOptions};
    let (syntax, is_ts) = worklets_syntax(id);
    // Release mode leaves out the source location and the version; with no bundle mode and no relative
    // locations the transform reads no working directory and writes no file.
    let options = Options::Worklets(WorkletsOptions {
        common: CommonOptions { filename: Some(id.to_string()), is_release: true, ..Default::default() },
        plugin_version: plugin_version.to_string(),
        ..Default::default()
    });
    run(WORKLETS, id, code, syntax, false, |cm, unresolved, top_level| {
        let worklets = swc_react_native_worklets::worklets(cm, options);
        if is_ts { Box::new((strip_types(unresolved, top_level), worklets)) } else { Box::new(worklets) }
    })
}

/// The syntax in which the worklets transform reads the module `id`, and whether it is TypeScript.
fn worklets_syntax(id: &str) -> (Syntax, bool) {
    let is_ts = id.ends_with(".ts") || id.ends_with(".tsx");
    let syntax = if is_ts {
        Syntax::Typescript(TsSyntax { tsx: id.ends_with(".tsx"), ..Default::default() })
    } else {
        Syntax::Es(EsSyntax { jsx: true, ..Default::default() })
    };
    (syntax, is_ts)
}

/// Writes a `'worklet'` directive into each function of `code` (the module `id`) that sits in an auto-worklet
/// position of the worklets transform, before React Compiler reads the module (see `worklet_sites`). The text is
/// otherwise unchanged: each edit is an insertion at the start of a function body (or a block around an arrow's
/// expression body). `None` when no function needs one; else the text and its insertions (for the places of the
/// report). `file` names the module in an error.
///
/// # Errors
///
/// A [`BuildError::NativeTransform`] with the step `worklet-directives` when `code` does not parse (the worklets
/// transform would refuse it too).
pub(crate) fn worklet_directives(file: &str, id: &str, code: &str) -> Result<Option<(String, Insertions)>, BuildError> {
    let failed = |reason: String| BuildError::NativeTransform { step: WORKLET_DIRECTIVES, file: file.to_string(), reason };
    // SWC's source file drops a byte-order mark at the start, so its offsets are offsets in the text with no BOM:
    // the edits apply to that text, and the BOM goes back in front.
    let (bom, code) = code.strip_prefix('\u{feff}').map_or(("", code), |rest| ("\u{feff}", rest));
    let (syntax, is_ts) = worklets_syntax(id);
    let edits = GLOBALS.set(&Globals::new(), || {
        let cm: Lrc<SourceMap> = Lrc::default();
        let handler = Handler::with_emitter(true, false, Box::new(Collected::default()));
        let helpers = Helpers::new(false);
        HANDLER.set(&handler, || {
            HELPERS.set(&helpers, || {
                let source = cm.new_source_file(FileName::Custom(file.to_string()).into(), code.to_string());
                let mut recovered = Vec::new();
                let parsed = parse_file_as_program(&source, syntax, EsVersion::latest(), None, &mut recovered)
                    .map_err(|e| failed(format!("{}{}", place(&cm, swc_common::Spanned::span(&e)), e.kind().msg())))?;
                if let Some(e) = recovered.first() {
                    return Err(failed(format!("{}{}", place(&cm, swc_common::Spanned::span(e)), e.kind().msg())));
                }
                // As the worklets step reads the module: resolved, then with no TypeScript.
                let mut read = parsed.clone();
                let (unresolved, top_level) = (Mark::new(), Mark::new());
                resolver(unresolved, top_level, false).process(&mut read);
                if is_ts {
                    strip_types(unresolved, top_level).process(&mut read);
                }
                Ok(super::worklet_sites::directive_edits(&read, &parsed, source.start_pos))
            })
        })
    })?;
    if edits.is_empty() {
        return Ok(None);
    }
    let mut out = String::with_capacity(bom.len() + code.len() + edits.len() * 16);
    out.push_str(bom);
    let (mut last, mut place, mut insertions) = (0, Place::default(), Vec::new());
    for (at, text) in edits {
        let before = code.get(last..at).ok_or_else(|| failed(format!("no character boundary at byte {at}")))?;
        out.push_str(before);
        place.advance(before);
        // The inserted text is ASCII: its length in bytes is its length in characters.
        insertions.push(Insertion { line: place.line, column: place.column, len: u32::try_from(text.len()).unwrap_or(u32::MAX) });
        out.push_str(text);
        place.advance(text);
        last = at;
    }
    out.push_str(&code[last..]);
    Ok(Some((out, Insertions::new(insertions))))
}

/// A place in a text with no BOM, as the report counts it: the line from 1 (a line ends at LF, CRLF or CR) and the
/// column from 1 in characters.
struct Place {
    line: u32,
    column: u32,
    after_cr: bool,
}

impl Default for Place {
    fn default() -> Self {
        Self { line: 1, column: 1, after_cr: false }
    }
}

impl Place {
    fn advance(&mut self, text: &str) {
        for c in text.chars() {
            match c {
                // The LF of a CRLF: the CR ended the line.
                '\n' if self.after_cr => self.after_cr = false,
                '\n' | '\r' => {
                    self.line += 1;
                    self.column = 1;
                    self.after_cr = c == '\r';
                }
                _ => {
                    self.column += 1;
                    self.after_cr = false;
                }
            }
        }
    }
}

/// The text of the statement that ends the prelude of a dev chunk (the last line of the dev `intro`). In the text for
/// Hermes ([`hermes_dev_text`]) each statement after it runs in a function, and the marker goes. It is an assignment,
/// because the dead-code step of the dev build drops a statement with no effect (a plain string).
pub(crate) const MODULE_SCOPE_MARKER: &str = "globalThis.__ferrobase_module_scope__ = true;";

/// The property that [`MODULE_SCOPE_MARKER`] sets.
const MODULE_SCOPE: &str = "__ferrobase_module_scope__";

/// The step name of [`hermes_dev_text`].
const HERMES_DEV: &str = "hermes-dev";

/// The text that Hermes runs, from the ESM text of a native dev chunk or patch (spec 8, ESM form; ruling R18).
/// Rolldown's dev mode builds only ESM, and Hermes runs a script:
/// - each `export` statement goes: a declaration stays as a declaration, `export default <expression>` becomes an
///   expression statement, and an export list goes;
/// - `import.meta` becomes `({})` (so `import.meta.hot` is `undefined`);
/// - a dynamic `import(x)` (Rolldown's runtime has one) becomes `globalThis.__ferrobase_dev__.load(x)`, the loader of the
///   shell;
/// - each statement after [`MODULE_SCOPE_MARKER`] runs in a function, so that a declaration of a module is not a
///   property of the global object (a script-level one can hide a lazy global of React Native). The prelude before the
///   marker stays at script scope: it sets globals on purpose. A text with no marker (a patch) gets no function;
/// - block scoping is lowered, as [`lower_block_scoping`] does.
///
/// # Errors
///
/// A [`BuildError::NativeTransform`] with the step `hermes-dev` when `code` does not parse, or when it imports or
/// re-exports a module (one chunk has no other module to import).
pub(crate) fn hermes_dev_text(code: &str) -> Result<String, BuildError> {
    transform(HERMES_DEV, BUNDLE_NAME, code, Syntax::Es(EsSyntax::default()), Read::Program, false, |_, program| {
        let unresolved = Mark::new();
        let top_level = Mark::new();
        resolver(unresolved, top_level, false).process(program);
        let mut body = script_body(std::mem::replace(program, Program::Script(Script::default())))?;
        body.visit_mut_with(&mut HermesSyntax { unresolved });
        let mut body = in_module_scope(body);
        let mut script = Program::Script(Script { body: std::mem::take(&mut body), ..Script::default() });
        swc_ecma_transforms_compat::es2015::block_scoping(unresolved).process(&mut script);
        hygiene().process(&mut script);
        fixer(None).process(&mut script);
        *program = script;
        Ok(())
    })
}

/// The statements of `program` as a script: see [`hermes_dev_text`] for the `export` statements. An import, and an
/// export with a source, is an error.
fn script_body(program: Program) -> Result<Vec<Stmt>, String> {
    let items = match program {
        Program::Script(script) => return Ok(script.body),
        Program::Module(module) => module.body,
    };
    let mut body = Vec::with_capacity(items.len());
    for item in items {
        let decl = match item {
            ModuleItem::Stmt(stmt) => {
                body.push(stmt);
                continue;
            }
            ModuleItem::ModuleDecl(decl) => decl,
        };
        match decl {
            ModuleDecl::ExportDecl(export) => body.push(Stmt::Decl(export.decl)),
            ModuleDecl::ExportNamed(NamedExport { src: None, .. }) => {}
            ModuleDecl::ExportDefaultExpr(export) => body.push(Stmt::Expr(ExprStmt { span: export.span, expr: export.expr })),
            ModuleDecl::ExportDefaultDecl(export) => match export.decl {
                DefaultDecl::Fn(FnExpr { ident: Some(ident), function }) => {
                    body.push(Stmt::Decl(Decl::Fn(FnDecl { ident, declare: false, function })));
                }
                DefaultDecl::Class(ClassExpr { ident: Some(ident), class }) => {
                    body.push(Stmt::Decl(Decl::Class(ClassDecl { ident, declare: false, class })));
                }
                DefaultDecl::Fn(function) => body.push(Stmt::Expr(ExprStmt { span: export.span, expr: Box::new(Expr::Fn(function)) })),
                DefaultDecl::Class(class) => body.push(Stmt::Expr(ExprStmt { span: export.span, expr: Box::new(Expr::Class(class)) })),
                DefaultDecl::TsInterfaceDecl(_) => {}
            },
            _ => return Err("the dev chunk imports or re-exports a module, and one chunk has no other module".to_string()),
        }
    }
    Ok(body)
}

/// `body` with each statement after the marker in `(function() { … })();`, and the marker gone. With no marker, `body`.
fn in_module_scope(mut body: Vec<Stmt>) -> Vec<Stmt> {
    let is_marker = |stmt: &Stmt| {
        let Stmt::Expr(ExprStmt { expr, .. }) = stmt else { return false };
        let Expr::Assign(AssignExpr { left: AssignTarget::Simple(SimpleAssignTarget::Member(member)), .. }) = &**expr else {
            return false;
        };
        matches!(&*member.obj, Expr::Ident(object) if object.sym == "globalThis")
            && matches!(&member.prop, MemberProp::Ident(name) if name.sym == MODULE_SCOPE)
    };
    let Some(at) = body.iter().position(is_marker) else { return body };
    let modules = body.split_off(at + 1);
    body.pop();
    let function = Function { body: Some(FunctionBody { span: DUMMY_SP, stmts: modules }), ..Function::default() };
    let callee = Expr::Paren(ParenExpr { span: DUMMY_SP, expr: Box::new(Expr::Fn(FnExpr { ident: None, function: Box::new(function) })) });
    let call = CallExpr { callee: Callee::Expr(Box::new(callee)), ..CallExpr::default() };
    body.push(Stmt::Expr(ExprStmt { span: DUMMY_SP, expr: Box::new(Expr::Call(call)) }));
    body
}

/// The rewrite of `import.meta` and of a dynamic `import()` in [`hermes_dev_text`].
struct HermesSyntax {
    /// The mark of the names that no scope declares (the global object's).
    unresolved: Mark,
}

impl VisitMut for HermesSyntax {
    fn visit_mut_expr(&mut self, expr: &mut Expr) {
        expr.visit_mut_children_with(self);
        if matches!(expr, Expr::MetaProp(MetaPropExpr { kind: MetaPropKind::ImportMeta, .. })) {
            *expr = Expr::Object(ObjectLit { span: DUMMY_SP, props: Vec::new() });
        }
    }

    fn visit_mut_callee(&mut self, callee: &mut Callee) {
        callee.visit_mut_children_with(self);
        if matches!(callee, Callee::Import(_)) {
            let global = Ident::new("globalThis".into(), DUMMY_SP, SyntaxContext::empty().apply_mark(self.unresolved));
            let member = |obj: Expr, prop: &str| {
                Expr::Member(MemberExpr {
                    span: DUMMY_SP,
                    obj: Box::new(obj),
                    prop: MemberProp::Ident(IdentName::new(prop.into(), DUMMY_SP)),
                })
            };
            *callee = Callee::Expr(Box::new(member(member(Expr::Ident(global), "__ferrobase_dev__"), "load")));
        }
    }
}

/// Lowers `let` and `const` to `var`, with a function for each loop turn where a closure captures the
/// binding. Hermes gives a loop one binding, so a closure made in a loop would read the last value.
///
/// # Errors
///
/// A [`BuildError::NativeTransform`] with the step `block-scoping` when `code` does not parse.
pub(crate) fn lower_block_scoping(code: &str, minify: bool) -> Result<String, BuildError> {
    run(BLOCK_SCOPING, BUNDLE_NAME, code, Syntax::Es(EsSyntax::default()), minify, |_, unresolved, _| {
        Box::new(swc_ecma_transforms_compat::es2015::block_scoping(unresolved))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_flow_strip_takes_react_native_files_and_files_with_a_flow_comment() {
        assert!(needs_flow_strip("/a/node_modules/react-native/index.js", ""));
        assert!(needs_flow_strip("/a/node_modules/@react-native/virtualized-lists/x.jsx", ""));
        assert!(needs_flow_strip("/a/node_modules/other/x.js", "/* @flow */"));
        assert!(!needs_flow_strip("/a/node_modules/other/x.js", "export const a = 1"));
        // TypeScript is Rolldown's to strip.
        assert!(!needs_flow_strip("/a/node_modules/react-native/x.ts", "// @flow"));
        assert!(!needs_flow_strip("/a/node_modules/react-native-web/x.js", ""));
    }

    #[test]
    fn a_parse_error_has_its_place() {
        let error = strip_flow("app/x.js", "const a = 1;\nconst = ;").unwrap_err();
        assert!(error.to_string().contains("line 2"), "{error}");
    }

    /// The form of React Native's `codegenNativeComponent.js`: it passes the file test but has no view
    /// config, and its inexact object type would not parse again after SWC printed it.
    #[test]
    fn a_flow_spec_with_an_inexact_object_type_gets_codegen_and_the_strip_in_one_pass() {
        let code = "// @flow\nexport type T<P extends {...}> = P;\nfunction codegenNativeComponent<Props extends {...}>(name: string): Props { return (name: any) }\nexport default codegenNativeComponent;\n";
        let id = "node_modules/react-native/Libraries/Utilities/codegenNativeComponent.js";
        assert!(is_codegen_spec(id, code));
        assert!(
            strip_flow(id, &codegen(id, code).unwrap()).is_err(),
            "SWC reads its printed `{{...}}` now: the one pass is no longer needed"
        );
        let out = codegen_and_strip_flow(id, code).unwrap();
        assert!(out.contains("function codegenNativeComponent(name)"), "{out}");
        assert!(!out.contains("__flow_spread"), "{out}");
    }

    /// Spec 8 (ESM form): the text of a dev chunk for Hermes. The statements before the marker stay at script scope;
    /// the rest runs in a function. No `export`, no `import.meta`, no `import()`; block scoping is lowered.
    #[test]
    fn the_hermes_text_of_a_dev_chunk() {
        let code = format!(
            "var kept = 1;\n{MODULE_SCOPE_MARKER}\nexport const hot = import.meta.hot;\nexport default function load() {{ return import(\"/x.js\"); }}\nfor (let i = 0; i < 2; i++) f(() => i);\nexport {{ hot as other }};\n"
        );
        let out = hermes_dev_text(&code).unwrap();
        assert!(out.starts_with("var kept = 1;\n(function() {"), "{out}");
        assert!(out.trim_end().ends_with("})();"), "{out}");
        for gone in ["export", "import.meta", "import(", MODULE_SCOPE_MARKER, "let i"] {
            assert!(!out.contains(gone), "{gone}: {out}");
        }
        assert!(out.contains("var hot = {}.hot;"), "{out}");
        assert!(out.contains("function load()"), "{out}");
        assert!(out.contains("globalThis.__ferrobase_dev__.load(\"/x.js\")"), "{out}");
        // A patch has no marker: no function scope, the rest is the same.
        let patch = hermes_dev_text("export const a = import.meta.hot;\n").unwrap();
        assert!(!patch.contains("(function()") && !patch.contains("export"), "{patch}");
        // One chunk imports no module: an import or a re-export with a source is an error.
        for refused in ["import a from \"a\";\n", "export * from \"a\";\n", "export { a } from \"a\";\n"] {
            let error = hermes_dev_text(refused).unwrap_err();
            assert_eq!(error.code(), "native_transform", "{refused}");
        }
    }
}
