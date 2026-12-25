//! The SWC passes of the native build: the view-config codegen (the work of
//! `@react-native/babel-plugin-codegen`), the Flow strip (React Native ships Flow source), the
//! Reanimated worklets transform, and the lowering for Hermes: async functions and generators (Hermes has
//! no async generators) and block scoping (Hermes gives a loop one binding for all its turns).
//!
//! Each pass parses the text, runs its transform and prints the result. SWC reports through a
//! thread-local handler; here it prints nothing, and the first error that it records fails the pass
//! with its message and place. A parse error, also one that the parser recovered from, is a
//! [`BuildError::NativeTransform`] that names the step and the file.
use std::sync::{Arc, Mutex, PoisonError};

use swc_common::{
    BytePos, DUMMY_SP, FileName, GLOBALS, Globals, Mark, SourceMap, Span, SyntaxContext,
    comments::{Comments, SingleThreadedComments},
    errors::{DiagnosticBuilder, HANDLER, Handler},
    sync::Lrc,
};
use swc_ecma_ast::{
    ArrowExpr, AssignExpr, AssignOp, AssignTarget, Bool, CallExpr, Callee, ClassDecl, ClassExpr, Decl, DefaultDecl, EsVersion, Expr,
    ExprOrSpread, ExprStmt, FnDecl, FnExpr, ForOfStmt, Function, FunctionBody, Ident, IdentName, Lit, MemberExpr, MemberProp, MetaPropExpr,
    MetaPropKind, ModuleDecl, ModuleItem, NamedExport, NewExpr, ObjectLit, ParenExpr, Pass, Program, Script, SeqExpr, SimpleAssignTarget,
    Stmt, Str,
};
use swc_ecma_codegen::{Emitter, text_writer::JsWriter};
use swc_ecma_parser::{EsSyntax, FlowSyntax, Syntax, TsSyntax, error::SyntaxError, parse_file_as_module, parse_file_as_program};
use swc_ecma_transforms_base::{
    fixer::fixer,
    helpers::{HELPERS, Helpers, inject_helpers},
    hygiene::hygiene,
    resolver,
};
use swc_ecma_visit::{VisitMut, VisitMutWith, VisitWith};

use super::maps::{self, Stepped};
use super::precheck::ScriptText;
use super::worklet_sites;
use crate::error::BuildError;
use crate::react_compiler::{Insertion, Insertions};

/// The step names of [`BuildError::NativeTransform`].
const CODEGEN: &str = "codegen";
const FLOW_STRIP: &str = "flow-strip";
const BLOCK_SCOPING: &str = "block-scoping";
const WORKLETS: &str = "worklets";
const WORKLET_DIRECTIVES: &str = "worklet-directives";
const CLASS_FIELDS: &str = "class-fields";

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
    /// As `Program`, with no error that only strict mode gives: the ESM text of a dev chunk holds the `__commonJS`
    /// bodies of packages, which are sloppy code ([`hermes_dev_text`]).
    SloppyProgram,
    /// As `Program`, and the printer keeps the comments of the source (`/*#__PURE__*/`, `/*! */`, `@license`): the
    /// steps that change a file of `node_modules` that Metro's Babel would print with its comments. The Flow strip
    /// prints with none (the recorded bundle ids hold that text).
    ProgramWithComments,
}

/// Whether `kind` is an error only in strict mode code. A module is strict, so the parser gives these for sloppy code
/// inside the ESM text of a dev chunk; the text for Hermes is a script with no added strict mode.
fn is_strict_mode_only(kind: &SyntaxError) -> bool {
    matches!(
        kind,
        SyntaxError::LegacyOctal
            | SyntaxError::LegacyDecimal
            | SyntaxError::InvalidIdentInStrict(_)
            | SyntaxError::EvalAndArgumentsInStrict
            | SyntaxError::WithInStrict
            | SyntaxError::LabelledFunctionInStrict
            | SyntaxError::TS1100
            | SyntaxError::TS1102
    )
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
    run_mapped(step, file, code, syntax, minify, false, pass).map(|stepped| stepped.code)
}

/// [`run`], with the map of the step when `maps` (the printer's map; the text is the same).
fn run_mapped(
    step: &'static str,
    file: &str,
    code: &str,
    syntax: Syntax,
    minify: bool,
    maps: bool,
    pass: impl FnOnce(Lrc<SourceMap>, Mark, Mark) -> Box<dyn Pass>,
) -> Result<Stepped, BuildError> {
    run_read(step, file, code, syntax, Read::Program, minify, maps, pass)
}

/// [`run_mapped`], with the way the source is read (`Read::ProgramWithComments` keeps the comments).
#[expect(clippy::too_many_arguments, reason = "the arguments of `run_mapped` and the way of the read")]
fn run_read(
    step: &'static str,
    file: &str,
    code: &str,
    syntax: Syntax,
    read: Read,
    minify: bool,
    maps: bool,
    pass: impl FnOnce(Lrc<SourceMap>, Mark, Mark) -> Box<dyn Pass>,
) -> Result<Stepped, BuildError> {
    transform_mapped(step, file, code, syntax, read, minify, maps, |cm, program| {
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
    transform_mapped(step, file, code, syntax, read, minify, false, work).map(|stepped| stepped.code)
}

/// [`transform`], with the map of the printed text to `code` when `maps`. The map's one source is `file`. The printer
/// is the same with and without the map, so the text is the same.
#[expect(clippy::too_many_arguments, reason = "the arguments of `transform` and the flag of the map")]
fn transform_mapped(
    step: &'static str,
    file: &str,
    code: &str,
    syntax: Syntax,
    read: Read,
    minify: bool,
    maps: bool,
    work: impl FnOnce(Lrc<SourceMap>, &mut Program) -> Result<(), String>,
) -> Result<Stepped, BuildError> {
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
                let comments = matches!(read, Read::ProgramWithComments).then(SingleThreadedComments::default);
                let comments = comments.as_ref().map(|comments| comments as &dyn Comments);
                let parsed = match read {
                    Read::Program | Read::SloppyProgram | Read::ProgramWithComments => {
                        parse_file_as_program(&source, syntax, EsVersion::latest(), comments, &mut recovered)
                    }
                    Read::Module => parse_file_as_module(&source, syntax, EsVersion::latest(), None, &mut recovered).map(Program::Module),
                };
                let mut program = parsed.map_err(|e| failed(format!("{}{}", place(&cm, swc_common::Spanned::span(&e)), e.kind().msg())))?;
                if matches!(read, Read::SloppyProgram) {
                    recovered.retain(|e| !is_strict_mode_only(e.kind()));
                }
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
                let mut places = Vec::new();
                {
                    let mut emitter = Emitter {
                        cfg: swc_ecma_codegen::Config::default().with_minify(minify),
                        cm: cm.clone(),
                        comments,
                        wr: JsWriter::new(cm.clone(), "\n", &mut out, maps.then_some(&mut places)),
                    };
                    emitter.emit_program(&program).map_err(|e| failed(format!("cannot print the result: {e}")))?;
                }
                let code = String::from_utf8(out).map_err(|e| failed(format!("the result is not UTF-8: {e}")))?;
                let map = if maps {
                    let built = cm.build_source_map(&places, None, swc_common::source_map::DefaultSourceMapGenConfig);
                    let mut json = Vec::new();
                    built.to_writer(&mut json).map_err(|e| failed(format!("cannot write the source map: {e}")))?;
                    let json = String::from_utf8(json).map_err(|e| failed(format!("the source map is not UTF-8: {e}")))?;
                    Some(maps::parse(&json, file)?)
                } else {
                    None
                };
                Ok(Stepped { code, map })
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
    codegen_with(id, code, false).map(|stepped| stepped.code)
}

/// [`codegen`] and its map.
///
/// # Errors
///
/// As [`codegen`].
pub(crate) fn codegen_mapped(id: &str, code: &str) -> Result<Stepped, BuildError> {
    codegen_with(id, code, true)
}

fn codegen_with(id: &str, code: &str, maps: bool) -> Result<Stepped, BuildError> {
    transform_mapped(CODEGEN, id, code, spec_syntax(id), Read::Module, false, maps, |cm, program| {
        let export = maps.then(|| default_export_span(program)).flatten();
        generate_view_config(id, cm, program)?;
        place_generated_code(program, export);
        Ok(())
    })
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
    codegen_and_strip_flow_with(id, code, false).map(|stepped| stepped.code)
}

/// [`codegen_and_strip_flow`] and its map.
///
/// # Errors
///
/// As [`codegen`].
pub(crate) fn codegen_and_strip_flow_mapped(id: &str, code: &str) -> Result<Stepped, BuildError> {
    codegen_and_strip_flow_with(id, code, true)
}

fn codegen_and_strip_flow_with(id: &str, code: &str, maps: bool) -> Result<Stepped, BuildError> {
    transform_mapped(CODEGEN, id, code, flow_syntax(), Read::Module, false, maps, |cm, program| {
        let export = maps.then(|| default_export_span(program)).flatten();
        generate_view_config(id, cm, program)?;
        place_generated_code(program, export);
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

/// The span of the default export of a module (the `codegenNativeComponent` call of a spec), if it has one.
fn default_export_span(program: &Program) -> Option<Span> {
    let Program::Module(module) = program else { return None };
    module.body.iter().find_map(|item| match item {
        ModuleItem::ModuleDecl(ModuleDecl::ExportDefaultExpr(export)) => Some(export.span),
        ModuleItem::ModuleDecl(ModuleDecl::ExportDefaultDecl(export)) => Some(export.span),
        _ => None,
    })
}

/// With the map of the codegen (`export`: the span of the spec's default export), each node that the codegen made has
/// no place in the spec, so it would map to no source. Each such node gets the place of the default export that it
/// replaces: the view config maps to the line of `codegenNativeComponent`. Only the mapped form does this; the
/// production text does not depend on it (the native_swc test `the_production_text_of_each_step_is_unchanged`).
fn place_generated_code(program: &mut Program, export: Option<Span>) {
    struct Place(Span);
    impl VisitMut for Place {
        fn visit_mut_span(&mut self, span: &mut Span) {
            if span.is_dummy() {
                *span = self.0;
            }
        }
    }
    if let Some(export) = export.filter(|span| !span.is_dummy()) {
        program.visit_mut_with(&mut Place(Span::new(export.lo, export.lo)));
    }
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

/// Whether the native build strips Flow types from a module by its name or a comment: a `.js` or `.jsx` file of React
/// Native (`react-native`, `@react-native/*`), which ship Flow source, or one that has a `@flow` comment. Another
/// script of `node_modules` gets the strip when its Flow parse finds Flow ([`needs_flow_strip_by_parse`]).
pub(crate) fn needs_flow_strip(id: &str, code: &str) -> bool {
    let id = id.replace('\\', "/");
    let is_js = id.ends_with(".js") || id.ends_with(".jsx");
    let in_react_native = id.contains("/node_modules/react-native/") || id.contains("/node_modules/@react-native/");
    is_js && (in_react_native || code.contains("@flow"))
}

/// The message of type arguments that make a Flow file with no `@flow` comment fail ([`needs_flow_strip_by_parse`]).
const AMBIGUOUS_TYPE_ARGUMENTS: &str =
    "type arguments in a file with Flow types and no `@flow` comment: Metro's Babel reads them as comparisons or refuses the file";

/// Whether a script of `node_modules` that [`needs_flow_strip`] does not take gets the Flow strip, as Metro gives it:
/// Metro's Babel preset (`@react-native/babel-preset` main.js:259-264) runs `@babel/plugin-transform-flow-strip-types`
/// on every file with `requireDirective` off, and its Flow syntax plugin parses types with no `@flow` comment
/// (`@babel/parser` `shouldParseTypes`: `all` or the pragma). Some packages ship Flow with no comment
/// (`react-native-blob-util` 0.25.1). The decision is Flow-aware ([`flow_finding`]), not "the plain parse fails": some
/// Flow is also plain JavaScript with another meaning. The scope is [`is_node_modules_script`] of `file`; app and
/// package source keep the rule of the comment.
///
/// `file` gives the module as the app shows it (`crate::sources::display`): the scope reads it, and an error names it.
/// `script` holds the text; its Oxc pre-check ([`ScriptText::clears_flow`]) skips the Flow parse of a script that can have
/// no Flow.
///
/// # Errors
///
/// A [`BuildError::NativeTransform`] with the step `flow-strip` and the place, when the file has Flow types and also
/// type arguments of a call, an optional call, a `new`, a tagged template, a JSX element or an instantiation before a
/// line break ([`FlowFinding::AmbiguousTypeArguments`]):
/// SWC's strip would give a call where Babel reads comparisons (or fails), so no output is right.
pub(crate) fn needs_flow_strip_by_parse(id: &str, script: &ScriptText<'_>, file: impl FnOnce() -> String) -> Result<bool, BuildError> {
    if needs_flow_strip(id, script.code()) {
        return Ok(false);
    }
    flow_parse_decision(id, script, file)
}

/// Whether the web build strips Flow types from a module: babel-preset-expo runs `@react-native/babel-preset` on the
/// web too, so the rule is the native build's, with one difference: a file of React Native's own packages with no
/// `@flow` comment gets the Flow parse ([`needs_flow_strip_by_parse`]'s rule) instead of the strip by its path. On the
/// web such a file comes from `react-native-web`, which ships plain JavaScript under `@react-native/*` (its copy of
/// `normalize-colors`, `@noflow`): a strip would reprint it for nothing.
///
/// # Errors
///
/// As [`needs_flow_strip_by_parse`].
pub(crate) fn needs_flow_strip_on_web(id: &str, script: &ScriptText<'_>, file: impl FnOnce() -> String) -> Result<bool, BuildError> {
    let path = id.replace('\\', "/");
    if (path.ends_with(".js") || path.ends_with(".jsx")) && script.code().contains("@flow") {
        return Ok(true);
    }
    flow_parse_decision(id, script, file)
}

/// Whether a module is a plain script of `node_modules`, the scope of the Flow parse ([`needs_flow_strip_by_parse`])
/// and of the class-field rule ([`strip_untyped_fields`]). `file` is the module as the app shows it
/// (`crate::sources::display`): it starts with `node_modules/` for a file in a `node_modules` folder inside the app or
/// in one that the app's packages resolve to outside it (a workspace root), and not for the app's own source when a
/// folder above the app has that name. Limit: a file outside the app (a linked folder) below a folder named
/// `node_modules` counts as one. The query is left out; the extension is `.js .jsx .mjs .cjs`.
pub(crate) fn is_node_modules_script(file: &str) -> bool {
    let path = file.split_once('?').map_or(file, |(path, _)| path).replace('\\', "/");
    path.starts_with("node_modules/") && [".js", ".jsx", ".mjs", ".cjs"].iter().any(|ext| path.ends_with(ext))
}

/// The decision of [`needs_flow_strip_by_parse`] after the test of the path and comment: the scope, then the Oxc
/// pre-check, then [`flow_finding`] for a script that the pre-check does not clear.
fn flow_parse_decision(id: &str, script: &ScriptText<'_>, file: impl FnOnce() -> String) -> Result<bool, BuildError> {
    let file = file();
    if !is_node_modules_script(&file) || script.clears_flow() {
        return Ok(false);
    }
    match flow_finding(id, script.code()) {
        FlowFinding::None => Ok(false),
        FlowFinding::Flow => Ok(true),
        FlowFinding::AmbiguousTypeArguments { line, column } => Err(BuildError::NativeTransform {
            step: FLOW_STRIP,
            file,
            reason: format!("line {line}, column {column}: {AMBIGUOUS_TYPE_ARGUMENTS}"),
        }),
    }
}

/// What SWC's Flow parse finds in a script ([`flow_finding`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FlowFinding {
    /// No node that only Flow has, or the parse failed.
    None,
    /// Nodes that only Flow has, and no type arguments of a call, a `new`, a tagged template or a JSX element.
    Flow,
    /// Nodes that only Flow has, and type arguments of a call, a `new`, a tagged template or a JSX element: the first
    /// such place (line and column from 1).
    AmbiguousTypeArguments { line: usize, column: usize },
}

/// Parses `code` as [`strip_flow`] does (Flow with JSX, enums, components and match) and looks for a node that only
/// Flow has ([`FlowNodes`]). A failed parse, or one with a recovered error, gives [`FlowFinding::None`]: the text goes
/// to Rolldown unchanged, which reports its own error with the file's name.
///
/// Flow that is also plain JavaScript with another meaning (the decision follows SWC's Flow parse, and Babel's reading
/// with no `@flow` comment where the two differ):
/// - `f<T>(x)`, `a?.b<T>(x)`, `new C<T>(x)`, `async<T>(x)`, ``tag<T>`s` ``: type arguments to SWC, two comparisons to Babel (its Flow
///   rules for them need the pragma). They do not count as Flow; in a file with Flow they are an error
///   ([`needs_flow_strip_by_parse`]). The type arguments of a JSX element (`<C<T> />`, which Babel refuses with no
///   pragma) are treated the same way.
/// - `a?.<T>(x)`: type arguments to both (Babel reads `?.<` with no pragma), so it counts as Flow.
/// - `x = a < b >` then a line break: an instantiation to SWC, comparisons to Babel; treated as type arguments above.
/// - `async <T>(x) => y`: a generic arrow to both.
/// - `a ? (b) : c => d`: a conditional to both.
/// - `type`/`declare` alone on a line before a declaration, and a class member `declare` alone on a line before a
///   field: SWC reads two statements (or two fields), or fails on `declare\nvar x = 2`; Babel reads a Flow declaration.
///   Known difference: such a file keeps its bytes here.
///
/// Known gaps: SWC's parser lowers Flow's `match` and a `component` declaration to JavaScript, so a file whose only
/// Flow is one of them (a component with no typed parameter) finds no Flow node and goes to Rolldown, which fails on it.
/// `x = a < b > as` then a line break and `c` (where `as` is a variable) parses as an `as` cast of an instantiation, so
/// the file counts as Flow and is stripped; plain JavaScript reads `x = (a < b) > as; c;`.
pub(crate) fn flow_finding(id: &str, code: &str) -> FlowFinding {
    GLOBALS.set(&Globals::new(), || {
        let cm: Lrc<SourceMap> = Lrc::default();
        let source = cm.new_source_file(FileName::Custom(id.to_string()).into(), code.to_string());
        let mut recovered = Vec::new();
        let Ok(program) = parse_file_as_program(&source, flow_syntax(), EsVersion::latest(), None, &mut recovered) else {
            return FlowFinding::None;
        };
        if !recovered.is_empty() {
            return FlowFinding::None;
        }
        let mut nodes = FlowNodes::default();
        program.visit_with(&mut nodes);
        match (nodes.flow, nodes.type_arguments) {
            (false, _) => FlowFinding::None,
            (true, None) => FlowFinding::Flow,
            (true, Some(span)) => {
                let at = cm.lookup_char_pos(span.lo);
                FlowFinding::AmbiguousTypeArguments { line: at.line, column: at.col_display + 1 }
            }
        }
    })
}

/// The visitor of [`flow_finding`]: `flow` when a node that only Flow has is found (a type annotation, a type
/// parameter declaration, type arguments other than those below, a type alias, interface, enum, `declare module`,
/// a type cast, `import type`/`typeof`, a type-only specifier, `export type`, a `declare` declaration or class field,
/// an optional binding, `implements`, a `this` parameter, type arguments right after `?.`); `type_arguments` is the first place of the
/// type arguments of a call (also an optional-chain call), a `new`, a tagged template, a JSX element or an
/// instantiation, which do not count.
#[derive(Default)]
struct FlowNodes {
    flow: bool,
    type_arguments: Option<Span>,
}

impl FlowNodes {
    fn type_arguments(&mut self, args: Option<&swc_ecma_ast::TsTypeParamInstantiation>) {
        if let Some(args) = args {
            self.type_arguments.get_or_insert(args.span);
        }
    }
}

/// Each method sets `flow` on a node that only Flow has, and does not visit inside it.
macro_rules! flow_nodes {
    ($($method:ident: $node:ident),* $(,)?) => {
        $(fn $method(&mut self, _: &swc_ecma_ast::$node) {
            self.flow = true;
        })*
    };
}

impl swc_ecma_visit::Visit for FlowNodes {
    flow_nodes!(
        visit_ts_type: TsType,
        visit_ts_type_ann: TsTypeAnn,
        visit_ts_type_param_decl: TsTypeParamDecl,
        visit_ts_type_param_instantiation: TsTypeParamInstantiation,
        visit_ts_expr_with_type_args: TsExprWithTypeArgs,
        visit_ts_this_param: TsThisParam,
        visit_ts_type_alias_decl: TsTypeAliasDecl,
        visit_ts_interface_decl: TsInterfaceDecl,
        visit_ts_enum_decl: TsEnumDecl,
        visit_ts_module_decl: TsModuleDecl,
        visit_ts_as_expr: TsAsExpr,
        visit_ts_satisfies_expr: TsSatisfiesExpr,
        visit_ts_type_assertion: TsTypeAssertion,
        visit_ts_const_assertion: TsConstAssertion,
        visit_ts_non_null_expr: TsNonNullExpr,
        visit_ts_param_prop: TsParamProp,
        visit_ts_import_equals_decl: TsImportEqualsDecl,
        visit_ts_export_assignment: TsExportAssignment,
        visit_ts_namespace_export_decl: TsNamespaceExportDecl,
    );

    fn visit_import_decl(&mut self, node: &swc_ecma_ast::ImportDecl) {
        self.flow |= node.type_only;
        node.visit_children_with(self);
    }
    fn visit_import_named_specifier(&mut self, node: &swc_ecma_ast::ImportNamedSpecifier) {
        self.flow |= node.is_type_only;
    }
    fn visit_named_export(&mut self, node: &swc_ecma_ast::NamedExport) {
        self.flow |= node.type_only;
        node.visit_children_with(self);
    }
    fn visit_export_named_specifier(&mut self, node: &swc_ecma_ast::ExportNamedSpecifier) {
        self.flow |= node.is_type_only;
    }
    fn visit_var_decl(&mut self, node: &swc_ecma_ast::VarDecl) {
        self.flow |= node.declare;
        node.visit_children_with(self);
    }
    fn visit_fn_decl(&mut self, node: &swc_ecma_ast::FnDecl) {
        self.flow |= node.declare;
        node.visit_children_with(self);
    }
    fn visit_class_decl(&mut self, node: &swc_ecma_ast::ClassDecl) {
        self.flow |= node.declare;
        node.visit_children_with(self);
    }
    fn visit_class_prop(&mut self, node: &swc_ecma_ast::ClassProp) {
        self.flow |= node.declare;
        node.visit_children_with(self);
    }
    fn visit_binding_ident(&mut self, node: &swc_ecma_ast::BindingIdent) {
        self.flow |= node.id.optional;
        node.visit_children_with(self);
    }
    fn visit_array_pat(&mut self, node: &swc_ecma_ast::ArrayPat) {
        self.flow |= node.optional;
        node.visit_children_with(self);
    }
    fn visit_object_pat(&mut self, node: &swc_ecma_ast::ObjectPat) {
        self.flow |= node.optional;
        node.visit_children_with(self);
    }
    // The type arguments of these are also plain JavaScript (see `flow_finding`): their place is kept, and the
    // visit goes on in the other parts only.
    fn visit_call_expr(&mut self, node: &swc_ecma_ast::CallExpr) {
        self.type_arguments(node.type_args.as_deref());
        node.callee.visit_with(self);
        node.args.visit_with(self);
    }
    // `a?.<T>(x)` is no plain JavaScript: Babel's Flow plugin reads `?.<` as type arguments with no `@flow` comment
    // (`@babel/parser` `parseSubscript`). Only that form gives an optional `OptCall` with type arguments.
    fn visit_opt_chain_expr(&mut self, node: &swc_ecma_ast::OptChainExpr) {
        match &*node.base {
            swc_ecma_ast::OptChainBase::Call(call) if node.optional && call.type_args.is_some() => {
                self.flow = true;
                call.callee.visit_with(self);
                call.args.visit_with(self);
            }
            _ => node.visit_children_with(self),
        }
    }
    // An optional-chain call (`a?.b<T>(x)` is `(a?.b < T) > x` in plain JavaScript).
    fn visit_opt_call(&mut self, node: &swc_ecma_ast::OptCall) {
        self.type_arguments(node.type_args.as_deref());
        node.callee.visit_with(self);
        node.args.visit_with(self);
    }
    // `x = a < b >` then a line break: the parser reads `a<b>` as an instantiation (Flow has none), plain JavaScript
    // reads comparisons.
    fn visit_ts_instantiation(&mut self, node: &swc_ecma_ast::TsInstantiation) {
        self.type_arguments(Some(&node.type_args));
        node.expr.visit_with(self);
    }
    fn visit_new_expr(&mut self, node: &swc_ecma_ast::NewExpr) {
        self.type_arguments(node.type_args.as_deref());
        node.callee.visit_with(self);
        node.args.visit_with(self);
    }
    fn visit_tagged_tpl(&mut self, node: &swc_ecma_ast::TaggedTpl) {
        self.type_arguments(node.type_params.as_deref());
        node.tag.visit_with(self);
        node.tpl.visit_with(self);
    }
    fn visit_jsx_opening_element(&mut self, node: &swc_ecma_ast::JSXOpeningElement) {
        self.type_arguments(node.type_args.as_deref());
        node.name.visit_with(self);
        node.attrs.visit_with(self);
    }
}

/// Removes Flow types, with Flow's match and component syntax. JSX stays; Rolldown transforms it afterwards.
///
/// # Errors
///
/// A [`BuildError::NativeTransform`] with the step `flow-strip` when `code` does not parse.
pub(crate) fn strip_flow(id: &str, code: &str) -> Result<String, BuildError> {
    strip_flow_with(id, code, false).map(|stepped| stepped.code)
}

/// [`strip_flow`] and its map.
///
/// # Errors
///
/// As [`strip_flow`].
pub(crate) fn strip_flow_mapped(id: &str, code: &str) -> Result<Stepped, BuildError> {
    strip_flow_with(id, code, true)
}

fn strip_flow_with(id: &str, code: &str, maps: bool) -> Result<Stepped, BuildError> {
    run_mapped(FLOW_STRIP, id, code, flow_syntax(), false, maps, |_, unresolved, top_level| {
        Box::new(strip_flow_types(unresolved, top_level))
    })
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
/// `View` for a type). SWC's type strip alone would drop such an import, as TypeScript does. The class fields follow
/// Babel's rule too (`BabelFlowClassFields`): a field with no value and no decorator is removed (typed or not), and a
/// `declare` field is an error. `flow_syntax` turns on the Flow rules of SWC's type strip (its doc: set it when the
/// strip reads `Syntax::Flow`): an enum member with no value has its name as its value, as Metro's
/// `babel-plugin-transform-flow-enums` gives it (TypeScript would give a number).
fn strip_flow_types(unresolved: Mark, top_level: Mark) -> impl Pass {
    let config = swc_ecma_transforms_typescript::Config {
        no_empty_export: true,
        verbatim_module_syntax: true,
        flow_syntax: true,
        ..Default::default()
    };
    (
        swc_ecma_visit::visit_mut_pass(BabelFlowImports),
        swc_ecma_visit::visit_mut_pass(BabelFlowClassFields),
        swc_ecma_transforms_typescript::typescript(config, unresolved, top_level),
    )
}

/// The message of a `declare` class field, which Metro's Flow strip refuses.
const DECLARE_FIELD: &str = "a `declare` class field is not allowed in Flow: Metro's Flow strip (allowDeclareFields off) refuses it";

/// The class-field rule of Babel's Flow strip (`@babel/plugin-transform-flow-strip-types` lib/index.js:73-96, with
/// `allowDeclareFields` off, as Metro's preset sets it in main.js:259-264 next to `preserveClasses`): a `declare`
/// field is an error, and a field with no value and no decorator is removed, in each class (a declaration or an
/// expression, also a nested class). SWC's type strip keeps such a field. Then the class transform defines it as
/// `undefined`, and React Native's `VirtualizedList` (under `FlatList` and `SectionList`) throws "property is not
/// configurable". Private fields, accessors and methods stay. This pass runs before the type strip, because the
/// type strip clears `declare`.
struct BabelFlowClassFields;

impl swc_ecma_visit::VisitMut for BabelFlowClassFields {
    fn visit_mut_class_members(&mut self, members: &mut Vec<swc_ecma_ast::ClassMember>) {
        use swc_ecma_ast::ClassMember;
        for member in members.iter() {
            if let ClassMember::ClassProp(prop) = member
                && prop.declare
            {
                HANDLER.with(|handler| handler.struct_span_err(prop.span, DECLARE_FIELD).emit());
            }
        }
        members.retain(|member| !is_untyped_field(member));
        members.visit_mut_children_with(self);
    }
}

/// Whether a class member is a field that [`BabelFlowClassFields`] removes ([`babel_removes_field`] on a public field).
fn is_untyped_field(member: &swc_ecma_ast::ClassMember) -> bool {
    matches!(member, swc_ecma_ast::ClassMember::ClassProp(prop) if babel_removes_field(prop.value.is_some(), !prop.decorators.is_empty()))
}

/// The class-field rule of Babel's Flow strip (its `ClassProperty` visitor): a public field (a key that is no private
/// name; not an `accessor`) goes when it has no value and no decorator. The one meaning of the rule: SWC's predicate
/// ([`is_untyped_field`], on a `ClassProp`) and the Oxc pre-check's (`precheck`, on a `PropertyDefinition` whose key is
/// no `PrivateIdentifier`) both call it. In a JavaScript program the two parsers give these nodes to the same fields:
/// a private field is SWC's `PrivateProp` and Oxc's private key, an `accessor` is SWC's `AutoAccessor` and Oxc's
/// `AccessorProperty`, and neither is taken.
pub(super) fn babel_removes_field(has_value: bool, has_decorators: bool) -> bool {
    !has_value && !has_decorators
}

/// Finds a field that [`BabelFlowClassFields`] removes, in any class.
#[derive(Default)]
struct UntypedFields {
    found: bool,
}

impl swc_ecma_visit::Visit for UntypedFields {
    fn visit_class_members(&mut self, members: &[swc_ecma_ast::ClassMember]) {
        self.found |= members.iter().any(is_untyped_field);
        if !self.found {
            members.visit_children_with(self);
        }
    }
}

/// The class-field rule of Metro's Babel on a plain script of `node_modules` that the Flow strip does not take: a
/// class field with no value and no decorator is removed (the rule of the Flow strip, [`BabelFlowClassFields`]), so a
/// value that a parent class sets survives. Metro's Babel removes such a field in every file, also with no Flow
/// (checked with `@react-native/babel-preset` 0.88.0: `class A extends B { x; }` keeps the `x` that `B` sets; a field
/// `x = undefined;` stays). The scope is [`is_node_modules_script`] of `file`, the module as the app shows it: app
/// source keeps the standard field, and Rolldown's TypeScript transform reads a `.ts` file. Package source installed
/// in `node_modules` (a client package's companion) keeps it too: the caller does not call this for such a module
/// (`native::untyped_fields`, `native::web_transforms`). `None`, with no
/// reprint, when the file has no such field or does not parse as JavaScript with JSX (then Rolldown reports its own
/// error). With `maps`, the map of the step. The other comments of the file stay, but a comment attached to a removed
/// field (`/** @type {X} */ x;`, `x; // note`) is dropped: SWC prints a comment only next to a node it prints, where
/// Babel's `path.remove()` moves it to a sibling. License and `/*#__PURE__*/` comments are not attached to a field.
/// `script` holds the text; its Oxc pre-check ([`ScriptText::clears_fields`]) skips SWC for a script with no such field.
///
/// # Errors
///
/// A [`BuildError::NativeTransform`] with the step `class-fields` when the pass fails.
pub(crate) fn strip_untyped_fields(id: &str, file: &str, script: &ScriptText<'_>, maps: bool) -> Result<Option<Stepped>, BuildError> {
    let code = script.code();
    if !is_node_modules_script(file) || !code.contains("class") || script.clears_fields() || !has_untyped_field(id, code) {
        return Ok(None);
    }
    let syntax = Syntax::Es(EsSyntax { jsx: true, ..Default::default() });
    run_read(CLASS_FIELDS, file, code, syntax, Read::ProgramWithComments, false, maps, |_, _, _| {
        Box::new(swc_ecma_visit::visit_mut_pass(BabelFlowClassFields))
    })
    .map(Some)
}

/// Whether `code` parses as JavaScript with JSX with no recovered error and has a field that [`BabelFlowClassFields`]
/// removes.
pub(super) fn has_untyped_field(id: &str, code: &str) -> bool {
    GLOBALS.set(&Globals::new(), || {
        let cm: Lrc<SourceMap> = Lrc::default();
        let source = cm.new_source_file(FileName::Custom(id.to_string()).into(), code.to_string());
        let mut recovered = Vec::new();
        let syntax = Syntax::Es(EsSyntax { jsx: true, ..Default::default() });
        let Ok(program) = parse_file_as_program(&source, syntax, EsVersion::latest(), None, &mut recovered) else {
            return false;
        };
        let mut fields = UntypedFields::default();
        program.visit_with(&mut fields);
        recovered.is_empty() && fields.found
    })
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

/// The packages that never get the worklets pass, as One's `shouldTransformWorklets` (`@vxrn/compiler`) has them:
/// React and React Native hold no worklets. One's Vite artifacts (`react-native-prebuilt`, `.vxrn/react-native`) do
/// not occur here.
const NO_WORKLETS: &[&str] = &[
    "/node_modules/react/",
    "/node_modules/react-dom/",
    "/node_modules/react-native/",
    "/node_modules/@react-native/",
    "/node_modules/react-native-web/",
];

/// Whether the native build runs the worklets transform on a module: a script (`.ts .tsx .js .jsx .mjs .cjs`) of the
/// app or of any package but React and React Native ([`NO_WORKLETS`]), whose text names worklets or one of the two
/// worklets packages, or has the words of an auto-worklet position ([`worklet_sites::may_have_sites`]). A package can
/// ship worklets in source (react-native-gesture-handler's hooks): One's `shouldTransformWorklets` sends every package
/// to the pass. The words are the transform's own detection, not One's coarser list (a bare `onChange` would send
/// most of `node_modules` through an SWC reprint for nothing): the transform marks no function in a text with none
/// of them. A declaration file (`.d.ts`) holds types only, so it is not a script. A Flow file (also one with no
/// `@flow` comment that [`needs_flow_strip_by_parse`] takes) gets the Flow strip before the pass.
pub(crate) fn needs_worklets(id: &str, code: &str) -> bool {
    let id = id.replace('\\', "/");
    let is_script = [".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs"].iter().any(|ext| id.ends_with(ext)) && !id.ends_with(".d.ts");
    is_script
        && !NO_WORKLETS.iter().any(|package| id.contains(package))
        && (code.contains("worklet")
            || code.contains("react-native-reanimated")
            || code.contains("react-native-worklets")
            || worklet_sites::may_have_sites(code))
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
    worklets_with(id, code, plugin_version, false, false).map(|stepped| stepped.code)
}

/// [`worklets`] and its map.
///
/// # Errors
///
/// As [`worklets`].
pub(crate) fn worklets_mapped(id: &str, code: &str, plugin_version: &str) -> Result<Stepped, BuildError> {
    worklets_with(id, code, plugin_version, true, false)
}

/// [`worklets`] for the web build, with its map when `maps`: the plugin's web option `omit_native_only_data` leaves
/// out each worklet's init data (its code text), which only the native runtime reads. The closure and the hash stay.
///
/// # Errors
///
/// As [`worklets`].
pub(crate) fn web_worklets(id: &str, code: &str, plugin_version: &str, maps: bool) -> Result<Stepped, BuildError> {
    worklets_with(id, code, plugin_version, maps, true)
}

fn worklets_with(id: &str, code: &str, plugin_version: &str, maps: bool, web: bool) -> Result<Stepped, BuildError> {
    use swc_react_native_worklets::{CommonOptions, Options, WorkletsOptions};
    let (syntax, is_ts) = worklets_syntax(id);
    // Release mode leaves out the source location and the version; with no bundle mode and no relative
    // locations the transform reads no working directory and writes no file.
    let options = Options::Worklets(WorkletsOptions {
        common: CommonOptions { filename: Some(id.to_string()), is_release: true, omit_native_only_data: web, ..Default::default() },
        plugin_version: plugin_version.to_string(),
        ..Default::default()
    });
    run_mapped(WORKLETS, id, code, syntax, false, maps, |cm, unresolved, top_level| {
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
                Ok(worklet_sites::directive_edits(&read, &parsed, source.start_pos))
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

/// The kind of text of [`hermes_dev_text`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HermesText {
    /// The whole chunk: the prelude, then [`MODULE_SCOPE_MARKER`], then the runtime and the modules.
    Chunk,
    /// A patch: the factories of the changed modules, with no prelude and no marker.
    Patch,
}

/// The start of the specifier of the one `import()` of Rolldown's dev runtime (`DevRuntime.loadLazyChunk`). The runtime
/// part of the dev client overrides that method; the text of the base class stays, and Hermes does not parse `import(`.
const RUNTIME_IMPORT_PREFIX: &str = "/@vite/lazy?id=";

/// The text that Hermes runs, from the ESM text of a native dev chunk or patch (spec 8, ESM form; ruling R18).
/// Rolldown's dev mode builds only ESM, and Hermes runs a script:
/// - each `export` statement goes: a declaration stays as a declaration, `export default <expression>` becomes an
///   expression statement, and an export list goes;
/// - `import.meta` becomes `({})` (so `import.meta.hot` is `undefined`);
/// - the `import()` of Rolldown's dev runtime (its specifier is a template that starts with
///   [`RUNTIME_IMPORT_PREFIX`]) becomes `globalThis.__ferrobase_dev__.load(x)`, the loader of the shell. Any other
///   `import()` of app source is an error: the build resolves each `import()` of app code with a plain string into the
///   chunk, so one that stays has a specifier that the build could not resolve. In a module of a package (`node_modules`)
///   it becomes a promise that is rejected with an error that names the module, as Metro gives at run time;
/// - a chunk: each statement after [`MODULE_SCOPE_MARKER`] (the exact statement) runs in a function, so that a
///   declaration of a module is not a property of the global object (a script-level one can hide a lazy global of React
///   Native). The prelude before the marker stays at script scope: it sets globals on purpose. A chunk with no marker is
///   an error;
/// - a patch: no function. A patch with the marker is an error;
/// - no strict mode is added, to the chunk or to a patch: the production IIFE adds none, and the `__commonJS` body of a
///   package is sloppy code (Review 7). The text is read with no error that only strict mode gives;
/// - top-level `await` is an error: the function of the module scope is not `async`. In a patch, Rolldown gives the
///   factory of a module with a top-level `await` as an `async` function, and that factory is the error;
/// - async functions and generators, and block scoping, are lowered, as [`lower_block_scoping`] does
///   ([`hermes_lowering`]). The helpers that the lowering uses are put once at the start of the script: of a chunk
///   before the prelude, and of each patch that uses one (it defines them again with the same text).
///
/// # Errors
///
/// A [`BuildError::NativeTransform`] with the step `hermes-dev` when `code` does not parse, when it imports or
/// re-exports a module (one chunk has no other module to import), for an `import()` that is not the runtime's, for a
/// top-level `await`, and for a marker that is missing from a chunk or present in a patch. The error of an `import()`
/// or of an `await` names its module.
pub(crate) fn hermes_dev_text(code: &str, kind: HermesText) -> Result<String, BuildError> {
    hermes_dev_text_with(code, kind, false).map(|stepped| stepped.code)
}

/// The map of [`hermes_dev_text`] (the text for Hermes and the lowering for Hermes are one SWC pass, so its map covers
/// the removed exports, the rewrites, the module scope and the lowered code; the helpers have no source position).
///
/// # Errors
///
/// As [`hermes_dev_text`].
pub(crate) fn hermes_dev_text_mapped(code: &str, kind: HermesText) -> Result<Stepped, BuildError> {
    hermes_dev_text_with(code, kind, true)
}

/// The checks of [`hermes_dev_text`] with no text made: each error of the step for `code`, and no other work after the
/// parse (no lowering, no printing of the program). The native dev engine runs it when a build ends, so a build that the
/// step would refuse is a failed build (Review 9).
///
/// # Errors
///
/// The errors of [`hermes_dev_text`], but an error of the lowering for Hermes or of the printer.
pub(crate) fn hermes_dev_check(code: &str, kind: HermesText) -> Result<(), BuildError> {
    transform_mapped(HERMES_DEV, BUNDLE_NAME, code, Syntax::Es(EsSyntax::default()), Read::SloppyProgram, false, false, |_, program| {
        checked_body(program, kind, Mark::new())?;
        // Nothing to print: the check gives no text.
        *program = Program::Script(Script::default());
        Ok(())
    })
    .map(|_| ())
}

/// The statements of `program` for [`hermes_dev_text`], after the rewrites and the checks of [`HermesSyntax`] and the
/// module scope of a chunk. `unresolved` is the mark of the global names. `program` is left empty.
fn checked_body(program: &mut Program, kind: HermesText, unresolved: Mark) -> Result<Vec<Stmt>, String> {
    let top_level = Mark::new();
    resolver(unresolved, top_level, false).process(program);
    let mut body = script_body(std::mem::replace(program, Program::Script(Script::default())))?;
    let mut syntax = HermesSyntax { unresolved, module: None, depth: 0, errors: Vec::new() };
    body.visit_mut_with(&mut syntax);
    if let Some(error) = syntax.errors.into_iter().next() {
        return Err(error);
    }
    match kind {
        HermesText::Chunk => in_module_scope(body),
        HermesText::Patch => {
            if body.iter().any(is_marker) {
                return Err(format!("a patch has the statement {MODULE_SCOPE_MARKER} of the end of the prelude"));
            }
            Ok(body)
        }
    }
}

fn hermes_dev_text_with(code: &str, kind: HermesText, maps: bool) -> Result<Stepped, BuildError> {
    transform_mapped(HERMES_DEV, BUNDLE_NAME, code, Syntax::Es(EsSyntax::default()), Read::SloppyProgram, false, maps, |_, program| {
        let unresolved = Mark::new();
        let mut body = checked_body(program, kind, unresolved)?;
        let mut script = Program::Script(Script { body: std::mem::take(&mut body), ..Script::default() });
        hermes_lowering(unresolved).process(&mut script);
        inject_helpers(unresolved).process(&mut script);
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

/// Whether `stmt` is exactly [`MODULE_SCOPE_MARKER`]: `globalThis.__ferrobase_module_scope__ = true;`.
fn is_marker(stmt: &Stmt) -> bool {
    let Stmt::Expr(ExprStmt { expr, .. }) = stmt else { return false };
    let Expr::Assign(AssignExpr { op: AssignOp::Assign, left: AssignTarget::Simple(SimpleAssignTarget::Member(member)), right, .. }) =
        &**expr
    else {
        return false;
    };
    matches!(&*member.obj, Expr::Ident(object) if object.sym == "globalThis")
        && matches!(&member.prop, MemberProp::Ident(name) if name.sym == MODULE_SCOPE)
        && matches!(&**right, Expr::Lit(Lit::Bool(Bool { value: true, .. })))
}

/// `body` with each statement after the marker in `(function() { … })();`, and the marker gone. The function adds no
/// strict mode, as the production IIFE adds none: the `__commonJS` body of a package stays sloppy code (Review 7).
///
/// # Errors
///
/// A text when `body` has no marker, or more than one.
fn in_module_scope(mut body: Vec<Stmt>) -> Result<Vec<Stmt>, String> {
    let Some(at) = body.iter().position(is_marker) else {
        return Err(format!("the dev chunk has no statement {MODULE_SCOPE_MARKER} at the end of its prelude"));
    };
    let modules = body.split_off(at + 1);
    if modules.iter().any(is_marker) {
        return Err(format!("the dev chunk has the statement {MODULE_SCOPE_MARKER} more than one time"));
    }
    body.pop();
    let function = Function { body: Some(FunctionBody { span: DUMMY_SP, stmts: modules }), ..Function::default() };
    let callee = Expr::Paren(ParenExpr { span: DUMMY_SP, expr: Box::new(Expr::Fn(FnExpr { ident: None, function: Box::new(function) })) });
    let call = CallExpr { callee: Callee::Expr(Box::new(callee)), ..CallExpr::default() };
    body.push(Stmt::Expr(ExprStmt { span: DUMMY_SP, expr: Box::new(Expr::Call(call)) }));
    Ok(body)
}

/// The rewrite of `import.meta` and of the runtime's `import()` in [`hermes_dev_text`], and the checks of the other
/// `import()` calls and of top-level `await`.
struct HermesSyntax {
    /// The mark of the names that no scope declares (the global object's).
    unresolved: Mark,
    /// The module whose code the visit is in: the id of the last `__rolldown_runtime__.createModuleHotContext("<id>")`
    /// or `registerFactory("<id>", …)` before this place. `None`: the dev runtime, before the first module.
    module: Option<String>,
    /// The depth of functions around this place: 0 is the top level of the text.
    depth: u32,
    /// The errors, in the order of the text.
    errors: Vec<String>,
}

impl HermesSyntax {
    /// The module of this place, as an error names it.
    fn module(&self) -> String {
        self.module.clone().unwrap_or_else(|| "the dev runtime".to_string())
    }

    fn top_level_await(&mut self) {
        let module = self.module();
        self.errors.push(format!(
            "{module}: top-level await; the native dev text runs the modules in a plain function, and Hermes has no top-level await: move the await into an async function"
        ));
    }
}

/// The module id of a call `__rolldown_runtime__.createModuleHotContext("<id>")` or
/// `__rolldown_runtime__.registerFactory("<id>", …)`.
fn module_of_call(call: &CallExpr) -> Option<String> {
    let Callee::Expr(callee) = &call.callee else { return None };
    let Expr::Member(MemberExpr { obj, prop: MemberProp::Ident(name), .. }) = &**callee else { return None };
    let runtime = matches!(&**obj, Expr::Ident(object) if object.sym == "__rolldown_runtime__");
    if !runtime || !(name.sym == "createModuleHotContext" || name.sym == "registerFactory") {
        return None;
    }
    let first = call.args.first()?;
    let Expr::Lit(Lit::Str(id)) = &*first.expr else { return None };
    id.value.as_str().map(String::from)
}

/// Whether `call` is the `import()` of Rolldown's `DevRuntime.loadLazyChunk`: one argument, a template whose text
/// starts with [`RUNTIME_IMPORT_PREFIX`].
fn is_runtime_import(call: &CallExpr) -> bool {
    let [argument] = call.args.as_slice() else { return false };
    argument.spread.is_none()
        && matches!(&*argument.expr, Expr::Tpl(template) if template.quasis.first().is_some_and(|first| first.raw.starts_with(RUNTIME_IMPORT_PREFIX)))
}

/// Whether `module` (a module id of the dev chunk, relative to the app) is a file of a package.
fn is_package_module(module: &str) -> bool {
    module.split('/').any(|part| part == "node_modules")
}

/// Whether `call` (a `registerFactory` call) gives an `async` factory: Rolldown makes one for a module with top-level
/// `await`.
fn is_async_factory(call: &CallExpr) -> bool {
    call.args.get(1).is_some_and(|factory| match &*factory.expr {
        Expr::Fn(FnExpr { function, .. }) => function.is_async,
        Expr::Arrow(arrow) => arrow.is_async,
        _ => false,
    })
}

/// `(<the specifier>, Promise.reject(new Error("<module>: …")))`: the `import()` with a computed specifier of a package,
/// which fails when it runs, as Metro's does. The specifier is still evaluated, as `import()` does.
fn rejected_import(call: &CallExpr, module: &str, unresolved: Mark) -> Expr {
    let global = |name: &str| Expr::Ident(Ident::new(name.into(), DUMMY_SP, SyntaxContext::empty().apply_mark(unresolved)));
    let message = format!(
        "{module}: a dynamic import() with a specifier that is not a plain string; the native dev build cannot load it (as Metro, it fails when it runs)"
    );
    let error = Expr::New(NewExpr {
        span: DUMMY_SP,
        callee: Box::new(global("Error")),
        args: Some(vec![ExprOrSpread {
            spread: None,
            expr: Box::new(Expr::Lit(Lit::Str(Str { span: DUMMY_SP, value: message.into(), raw: None }))),
        }]),
        ..NewExpr::default()
    });
    let reject = Expr::Call(CallExpr {
        callee: Callee::Expr(Box::new(Expr::Member(MemberExpr {
            span: DUMMY_SP,
            obj: Box::new(global("Promise")),
            prop: MemberProp::Ident(IdentName::new("reject".into(), DUMMY_SP)),
        }))),
        args: vec![ExprOrSpread { spread: None, expr: Box::new(error) }],
        ..CallExpr::default()
    });
    let mut exprs: Vec<Box<Expr>> = call.args.iter().map(|argument| argument.expr.clone()).collect();
    exprs.push(Box::new(reject));
    Expr::Paren(ParenExpr { span: DUMMY_SP, expr: Box::new(Expr::Seq(SeqExpr { span: DUMMY_SP, exprs })) })
}

impl VisitMut for HermesSyntax {
    fn visit_mut_for_of_stmt(&mut self, stmt: &mut ForOfStmt) {
        if stmt.is_await && self.depth == 0 {
            self.top_level_await();
        }
        stmt.visit_mut_children_with(self);
    }

    // A module whose call is inside a function (the `__commonJS` body of a package) ends with that function: the code
    // after it is of the module before it.
    fn visit_mut_function(&mut self, function: &mut Function) {
        let module = self.module.clone();
        self.depth += 1;
        function.visit_mut_children_with(self);
        self.depth -= 1;
        self.module = module;
    }

    fn visit_mut_arrow_expr(&mut self, arrow: &mut ArrowExpr) {
        let module = self.module.clone();
        self.depth += 1;
        arrow.visit_mut_children_with(self);
        self.depth -= 1;
        self.module = module;
    }

    fn visit_mut_expr(&mut self, expr: &mut Expr) {
        if matches!(expr, Expr::Await(_)) && self.depth == 0 {
            self.top_level_await();
        }
        expr.visit_mut_children_with(self);
        match expr {
            Expr::MetaProp(MetaPropExpr { kind: MetaPropKind::ImportMeta, .. }) => {
                *expr = Expr::Object(ObjectLit { span: DUMMY_SP, props: Vec::new() });
            }
            Expr::Call(call) if matches!(call.callee, Callee::Import(_)) && !is_runtime_import(call) => {
                let module = self.module();
                if is_package_module(&module) {
                    // As Metro: the build goes on, and the call fails when it runs.
                    *expr = rejected_import(call, &module, self.unresolved);
                } else {
                    self.errors.push(format!(
                        "{module}: a dynamic import() that the build did not resolve into the chunk (its specifier is not a plain string, or names no module); the native dev text has no loader for it: write import('<path>') with a plain string"
                    ));
                }
            }
            _ => {}
        }
    }

    fn visit_mut_call_expr(&mut self, call: &mut CallExpr) {
        if let Some(module) = module_of_call(call) {
            if is_async_factory(call) {
                self.module = Some(module.clone());
                self.top_level_await();
            }
            self.module = Some(module);
        }
        // Any other `import()`: `visit_mut_expr` replaces it or records the error.
        if matches!(call.callee, Callee::Import(_)) && is_runtime_import(call) {
            let global = Ident::new("globalThis".into(), DUMMY_SP, SyntaxContext::empty().apply_mark(self.unresolved));
            let member = |obj: Expr, prop: &str| {
                Expr::Member(MemberExpr {
                    span: DUMMY_SP,
                    obj: Box::new(obj),
                    prop: MemberProp::Ident(IdentName::new(prop.into(), DUMMY_SP)),
                })
            };
            call.callee = Callee::Expr(Box::new(member(member(Expr::Ident(global), "__ferrobase_dev__"), "load")));
        }
        call.visit_mut_children_with(self);
    }
}

/// Lowers async generators (functions and methods) and every async function to generators that SWC's helpers wrap.
/// Hermes has no async generators (hermesc: "async generators are unsupported"); Metro's preset lowers them and all
/// async functions (`@react-native/babel-preset`, `src/configs/main.js`, lines 192-197). The async functions must go
/// too: SWC's lowering of async generators alone leaves an async arrow inside one with the generator's `yield`.
/// `unresolved` is the mark of the global names.
fn async_lowering(unresolved: Mark) -> impl Pass {
    let mut options = swc_ecma_transformer::Options::default();
    options.unresolved_ctxt = SyntaxContext::empty().apply_mark(unresolved);
    options.env.es2017.async_to_generator = true;
    options.env.es2017.async_generator_functions = true;
    swc_ecma_transformer::hook_pass(swc_ecma_transformer::transform_hook(options))
}

/// The lowering for Hermes: async functions and generators, then block scoping. The caller injects the helpers once,
/// after it.
fn hermes_lowering(unresolved: Mark) -> impl Pass {
    (async_lowering(unresolved), swc_ecma_transforms_compat::es2015::block_scoping(unresolved))
}

/// The lowering for Hermes ([`hermes_lowering`]), with the helpers it uses at the start of the script.
///
/// It lowers async generators (Hermes has none) and async functions (as Metro's preset does), and it lowers `let` and
/// `const` to `var`, with a function for each loop turn where a closure captures the binding (Hermes gives a loop one
/// binding, so a closure made in a loop would read the last value).
///
/// # Errors
///
/// A [`BuildError::NativeTransform`] with the step `block-scoping` when `code` does not parse.
pub(crate) fn lower_block_scoping(code: &str, minify: bool) -> Result<String, BuildError> {
    run(BLOCK_SCOPING, BUNDLE_NAME, code, Syntax::Es(EsSyntax::default()), minify, |_, unresolved, _| Box::new(hermes_lowering(unresolved)))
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

    /// Each kind of node that only Flow has, one line each, makes the file Flow. A Flow `enum` is a node of its own
    /// (`TsEnumDecl`). A `component` declaration is lowered by the parser: with a typed parameter its type is the Flow
    /// node; with none it gives no Flow node (the gap named in `flow_finding`).
    #[test]
    fn each_flow_only_node_is_found_by_the_flow_parse() {
        for code in [
            "const a: number = 1;\n",
            "function f(x?) {}\n",
            "function f({ a }?) {}\n",
            "function f([a]?) {}\n",
            "function f(this: T) {}\n",
            "function f(): void {}\n",
            "const g = (x): number => x;\n",
            "function f<T>(x) {}\n",
            "const h = <T>(x) => x;\n",
            "class C<T> {}\n",
            "class C extends B<T> {}\n",
            "class C implements I {}\n",
            "class C { x: number = 1 }\n",
            "class C { declare x: number }\n",
            "import type { T } from './t';\n",
            "import { type T } from './t';\n",
            "import typeof T from './t';\n",
            "import { typeof T } from './t';\n",
            "export type { T } from './t';\n",
            "export type T = number;\n",
            "export interface I {}\n",
            "type T = number;\n",
            "opaque type T = number;\n",
            "interface I {}\n",
            "declare var x: number;\n",
            "declare function f(): void;\n",
            "declare class C {}\n",
            "declare module 'm' {}\n",
            "declare export function f(): void;\n",
            "declare module.exports: { a: number };\n",
            "const b = (a: any);\n",
            "enum E {A, B}\n",
            "component Foo(x: number) { return x }\n",
            "const r = a?.<T>(x);\n",
        ] {
            assert_eq!(flow_finding("a.js", code), FlowFinding::Flow, "{code}");
        }
    }

    /// Type arguments of a call, an optional call (`a?.b<T>(x)`), a `new`, an `async` call, a tagged template, a JSX
    /// element and an instantiation before a line break (`x = a < b >\n c`) are no Flow (plain JavaScript to Babel
    /// with no `@flow` comment), nor is plain JavaScript, a failed parse, a `component` with no typed parameter, or a
    /// `match` with no type.
    #[test]
    fn plain_javascript_and_ambiguous_type_arguments_are_no_flow() {
        for code in [
            "const a = { b: 1 };\n",
            "const e = <p a={1} />;\n",
            "const r = f<T>(x);\n",
            "const r = new C<T>(x);\n",
            "const r = async<T>(x);\n",
            "const r = tag<T>`s`;\n",
            "const r = <C<T> />;\n",
            "const r = a?.b<T>(x);\n",
            "const r = a?.b.c<T>(x);\n",
            "var a = 1, b = 2, c = 3, x;\nx = a < b >\n c;\n",
            "const r = a ? (b) : c => c;\n",
            "const = ;\n",
            "type\nT = 1;\n",
            "component Foo() { return 1 }\n",
            "const m = match (x) { 1 => true, _ => false };\n",
        ] {
            assert_eq!(flow_finding("a.js", code), FlowFinding::None, "{code}");
        }
    }

    /// Flow and ambiguous type arguments: the first place of the type arguments.
    #[test]
    fn ambiguous_type_arguments_in_a_flow_file_have_their_place() {
        let finding = flow_finding("a.js", "const n: number = 1;\nconst r = g(f<T>(x), new C<U>());\n");
        assert_eq!(finding, FlowFinding::AmbiguousTypeArguments { line: 2, column: 14 });
        let error = needs_flow_strip_by_parse("/a/node_modules/p/a.js", &ScriptText::new("const n: number = 1;\nf<T>(n);\n"), || {
            "node_modules/p/a.js".into()
        })
        .unwrap_err();
        let text = error.to_string();
        assert!(text.contains("node_modules/p/a.js") && text.contains("line 2, column 2"), "{text}");
        assert!(text.ends_with("Metro's Babel reads them as comparisons or refuses the file"), "{text}");
        assert!(text.contains("column 2: type arguments in a file"), "{text}");
    }

    /// The scope of the parse decision: a script of `node_modules` as the app shows it (the query left out) that the
    /// name-and-comment test does not take; not app source (also when a folder above the app is named `node_modules`),
    /// not TypeScript, not React Native (the name test takes it already).
    #[test]
    fn the_parse_decision_takes_only_scripts_of_node_modules() {
        let flow = "const a: number = 1;\n";
        use std::path::Path;
        let app = Path::new("/w/node_modules/proj");
        let decide = |id: &str, code: &str| {
            needs_flow_strip_by_parse(id, &ScriptText::new(code), || crate::sources::display(app, Path::new(id))).unwrap()
        };
        for id in [
            "/w/node_modules/proj/node_modules/p/a.js",
            "/w/node_modules/proj/node_modules/p/a.jsx",
            "/w/node_modules/proj/node_modules/p/a.mjs",
            "/w/node_modules/proj/node_modules/p/a.cjs",
            "/w/node_modules/proj/node_modules/p/a.js?v=1",
            "/w/node_modules/hoisted/a.js",
        ] {
            assert!(decide(id, flow), "{id}");
        }
        assert!(
            needs_flow_strip_by_parse("C:\\a\\node_modules\\p\\a.js", &ScriptText::new(flow), || "node_modules\\p\\a.js".to_string())
                .unwrap()
        );
        for id in [
            "/w/node_modules/proj/app/a.js",
            "/w/node_modules/proj/node_modules/p/a.ts",
            "/w/node_modules/proj/node_modules/p/a.tsx",
            "/w/node_modules/proj/node_modules/p/a.json",
            "/w/node_modules/proj/node_modules/react-native/a.js",
        ] {
            assert!(!decide(id, flow), "{id}");
        }
        assert!(!decide("/w/node_modules/proj/node_modules/p/a.js", "// @flow\nconst a: number = 1;\n"));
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

    /// G41: Babel's Flow strip removes a class field with no value. Kept, the class transform defines it as
    /// `undefined`, and React Native's `VirtualizedList` throws "property is not configurable".
    #[test]
    fn the_flow_strip_removes_a_field_with_no_value() {
        let code = "// @flow\nclass A { state: State; static s: number; [k]: T; n: number = 1; m = 2; #p: string; #q: number = 3; get g(): number { return 1 } h() { class D { z: T } } w = class { v: T }; }\nconst B = class { x: T; y: T = 1 };\n";
        let out = strip_flow("x.js", code).unwrap();
        for removed in ["state", "static s", "[k]"] {
            assert!(!out.contains(removed), "`{removed}` stays: {out}");
        }
        for kept in ["n = 1", "m = 2", "#p", "#q = 3", "get g()", "h()", "y = 1", "w ="] {
            assert!(out.contains(kept), "`{kept}` is gone: {out}");
        }
        // The short fields (`z`, `v`, `x`) leave an empty class, or a class whose first member is the next field.
        let compact: String = out.chars().filter(|c| !c.is_whitespace()).collect();
        for shape in ["classD{}", "w=class{}", "B=class{y=1"] {
            assert!(compact.contains(shape), "no `{shape}`: {out}");
        }
    }

    /// Babel's rule does not read the type: a field with no type and no value goes too.
    #[test]
    fn the_flow_strip_removes_an_untyped_field_with_no_value() {
        let out = strip_flow("x.js", "// @flow\nclass A { x }\nclass B { y; z = 1 }\n").unwrap();
        let compact: String = out.chars().filter(|c| !c.is_whitespace()).collect();
        for shape in ["classA{}", "classB{z=1;}"] {
            assert!(compact.contains(shape), "no `{shape}`: {out}");
        }
    }

    #[test]
    fn a_declare_field_is_an_error_with_its_place() {
        let error = strip_flow("x.js", "// @flow\nclass A {\n  declare x: number;\n}\n").unwrap_err().to_string();
        assert!(error.contains("declare"), "{error}");
        assert!(error.contains("line 3"), "{error}");
        assert!(error.starts_with("x.js:"), "{error}");
        assert!(error.contains("flow-strip"), "{error}");
    }

    /// Babel keeps a field with a decorator. The Flow parse refuses decorators today, so the test builds the AST.
    #[test]
    fn a_field_with_a_decorator_stays() {
        use swc_ecma_ast::{ClassMember, Decorator};
        GLOBALS.set(&Globals::new(), || {
            let cm: Lrc<SourceMap> = Lrc::default();
            let source = cm.new_source_file(FileName::Custom("x.js".to_string()).into(), "class A { x: T; }".to_string());
            let mut module = parse_file_as_module(&source, flow_syntax(), EsVersion::latest(), None, &mut Vec::new()).unwrap();
            let ModuleItem::Stmt(Stmt::Decl(Decl::Class(class))) = &mut module.body[0] else { panic!("not a class") };
            let ClassMember::ClassProp(prop) = &mut class.class.body[0] else { panic!("not a field") };
            prop.decorators.push(Decorator { span: DUMMY_SP, expr: Box::new(Expr::Ident(Ident::new_no_ctxt("d".into(), DUMMY_SP))) });
            module.visit_mut_with(&mut BabelFlowClassFields);
            let Stmt::Decl(Decl::Class(class)) = &module.body[0].as_stmt().unwrap() else { panic!("not a class") };
            assert_eq!(class.class.body.len(), 1);
        });
    }

    #[test]
    fn a_flow_spec_keeps_the_rule() {
        let code = "// @flow\nexport type T<P extends {...}> = P;\nfunction codegenNativeComponent<Props extends {...}>(name: string): Props { return (name: any) }\nexport default codegenNativeComponent;\nclass C { f: string; }\n";
        let id = "node_modules/react-native/Libraries/Utilities/codegenNativeComponent.js";
        let out = codegen_and_strip_flow(id, code).unwrap();
        assert!(!out.contains("f;"), "{out}");
    }

    /// A Flow spec gets the strip in the codegen pass, so a `declare` field there is the same error, of the codegen step.
    #[test]
    fn a_declare_field_in_a_flow_spec_is_an_error_with_its_place() {
        let code = "// @flow\nexport type T<P extends {...}> = P;\nfunction codegenNativeComponent<Props extends {...}>(name: string): Props { return (name: any) }\nexport default codegenNativeComponent;\nclass C {\n  declare f: string;\n}\n";
        let id = "node_modules/react-native/Libraries/Utilities/codegenNativeComponent.js";
        let error = codegen_and_strip_flow(id, code).unwrap_err().to_string();
        assert!(error.contains(DECLARE_FIELD), "{error}");
        assert!(error.contains("line 6"), "{error}");
        assert!(error.starts_with(&format!("{id}:")), "{error}");
        assert!(error.contains(CODEGEN), "{error}");
    }

    /// Spec 8 (ESM form): the text of a dev chunk for Hermes. The statements before the marker stay at script scope;
    /// the rest runs in a function. No `export`, no `import.meta`, no `import()`; block scoping is lowered.
    /// The `import()` of Rolldown's `DevRuntime.loadLazyChunk`, as the dev chunk has it.
    const RUNTIME_IMPORT: &str = "class DevRuntime { loadLazyChunk(proxyModuleId) { return import(/* @vite-ignore */ `/@vite/lazy?id=${encodeURIComponent(proxyModuleId)}&clientId=${this.clientId}`); } }\n";

    #[test]
    fn the_hermes_text_of_a_dev_chunk() {
        let code = format!(
            "var kept = 1;\n{MODULE_SCOPE_MARKER}\n{RUNTIME_IMPORT}export const hot = import.meta.hot;\nexport default function load() {{ return 1; }}\nfor (let i = 0; i < 2; i++) f(() => i);\nexport {{ hot as other }};\n"
        );
        let out = hermes_dev_text(&code, HermesText::Chunk).unwrap();
        // Review 7, item 1: no added strict mode, as the production IIFE (a `__commonJS` body stays sloppy).
        assert!(out.starts_with("var kept = 1;\n(function() {\n"), "{out}");
        assert!(!out.contains("use strict"), "{out}");
        assert!(out.trim_end().ends_with("})();"), "{out}");
        for gone in ["export", "import.meta", "import(", MODULE_SCOPE_MARKER, "let i"] {
            assert!(!out.contains(gone), "{gone}: {out}");
        }
        assert!(out.contains("var hot = {}.hot;"), "{out}");
        assert!(out.contains("function load()"), "{out}");
        assert!(out.contains("globalThis.__ferrobase_dev__.load(`/@vite/lazy?id="), "{out}");
        // A patch has no marker: no function scope and no added strict mode; the rest is the same.
        let patch = hermes_dev_text("export const a = import.meta.hot;\n", HermesText::Patch).unwrap();
        assert!(!patch.contains("use strict"), "{patch}");
        assert!(!patch.contains("(function()") && !patch.contains("export"), "{patch}");
        // One chunk imports no module: an import or a re-export with a source is an error.
        for refused in ["import a from \"a\";\n", "export * from \"a\";\n", "export { a } from \"a\";\n"] {
            let error = hermes_dev_text(refused, HermesText::Patch).unwrap_err();
            assert_eq!(error.code(), "native_transform", "{refused}");
        }
    }

    /// Review 3, item 5: only the runtime's own `import()` is rewritten. An `import()` of app code that the build did
    /// not resolve (a computed specifier) is an error that names the module and the syntax.
    #[test]
    fn an_import_that_is_not_the_runtimes_is_refused_with_its_module() {
        let cases =
            [("import(name)", HermesText::Chunk), ("import(`./${name}.js`)", HermesText::Chunk), ("import(\"./x.js\")", HermesText::Patch)];
        for (call, kind) in cases {
            let prelude = if kind == HermesText::Chunk { format!("{MODULE_SCOPE_MARKER}\n{RUNTIME_IMPORT}") } else { String::new() };
            let code = format!(
                "{prelude}__rolldown_runtime__.registerFactory(\"app/a.tsx\", function() {{}});\n__rolldown_runtime__.createModuleHotContext(\"app/b.tsx\");\nfunction load(name) {{ return {call}; }}\n"
            );
            let error = hermes_dev_text(&code, kind).unwrap_err().to_string();
            assert!(error.contains("app/b.tsx") && error.contains("import()"), "{call}: {error}");
        }
        // In a factory of a patch: the module of the factory.
        let code = "__rolldown_runtime__.registerFactory(\"app/c.tsx\", function() { return import(name); });\n";
        let error = hermes_dev_text(code, HermesText::Patch).unwrap_err().to_string();
        assert!(error.contains("app/c.tsx"), "{error}");
    }

    /// Review 3, item 6: top-level await cannot run in the function of the module scope.
    #[test]
    fn a_top_level_await_is_refused_with_its_name() {
        for body in ["await f();", "for await (const x of xs) f(x);"] {
            let code = format!("{MODULE_SCOPE_MARKER}\n__rolldown_runtime__.createModuleHotContext(\"app/t.tsx\");\n{body}\n");
            let error = hermes_dev_text(&code, HermesText::Chunk).unwrap_err().to_string();
            assert!(error.contains("top-level await") && error.contains("app/t.tsx"), "{body}: {error}");
        }
        // An await in an async function is not top-level.
        let code = format!("{MODULE_SCOPE_MARKER}\nasync function g() {{ await f(); }}\nconst h = async () => {{ await f(); }};\n");
        hermes_dev_text(&code, HermesText::Chunk).unwrap();
    }

    /// Review 7, item 2: Rolldown gives the factory of a module with top-level await in a patch as an `async` function.
    /// So the test is of the module (its factory), not of the depth of the `await` in the text.
    #[test]
    fn an_async_factory_of_a_patch_is_a_top_level_await() {
        let code = "__rolldown_runtime__.registerFactory(\"app/p.tsx\", async function(__rolldown_module_id__) { try { var y = await 1; } finally {} }, 1);\n";
        let error = hermes_dev_text(code, HermesText::Patch).unwrap_err().to_string();
        assert!(error.contains("top-level await") && error.contains("app/p.tsx"), "{error}");
        // An async function inside a plain factory is no top-level await.
        let code = "__rolldown_runtime__.registerFactory(\"app/q.tsx\", function() { async function g() { await 1; } return g; });\n";
        hermes_dev_text(code, HermesText::Patch).unwrap();
    }

    /// Review 7, item 1: a `__commonJS` body of a package keeps sloppy code (a leaked global, a legacy octal,
    /// `arguments.callee`, `with`), which the production IIFE runs.
    #[test]
    fn the_text_for_hermes_keeps_the_sloppy_code_of_a_commonjs_body() {
        let body = "leaked = 5; var n = 010; function f() { return arguments.callee; } with (o) { p(); }";
        let code = format!(
            "{MODULE_SCOPE_MARKER}\nvar require_lib = __commonJSMin(((exports, module) => {{ __rolldown_runtime__.createModuleHotContext(\"node_modules/lib/index.js\"); {body} }}));\nexport {{}};\n"
        );
        let out = hermes_dev_text(&code, HermesText::Chunk).unwrap();
        for kept in ["leaked = 5", "010", "arguments.callee", "with(o)"] {
            assert!(out.replace("with (o)", "with(o)").contains(kept), "{kept}: {out}");
        }
        assert!(!out.contains("use strict"), "{out}");
        let patch = format!("__rolldown_runtime__.registerFactory(\"node_modules/lib/index.js\", function(module) {{ {body} }});\n");
        hermes_dev_text(&patch, HermesText::Patch).unwrap();
    }

    /// Review 7, item 4: a computed `import()` in a package is not refused at the build: as Metro, it throws at run time
    /// with a message that names the module. App source keeps the refusal, also after the body of a package.
    #[test]
    fn a_computed_import_in_a_package_throws_at_run_time() {
        let package = "var require_lib = __commonJSMin(((exports, module) => { __rolldown_runtime__.createModuleHotContext(\"node_modules/lib/index.js\"); module.exports = function(n) { return import(n); }; }));\n";
        let code = format!("{MODULE_SCOPE_MARKER}\n{RUNTIME_IMPORT}{package}export {{}};\n");
        let out = hermes_dev_text(&code, HermesText::Chunk).unwrap();
        assert!(!out.contains("import(n)"), "{out}");
        assert!(out.contains("Promise.reject(new Error(") && out.contains("node_modules/lib/index.js"), "{out}");
        let patch = "__rolldown_runtime__.registerFactory(\"node_modules/lib/index.js\", function() { return import(n); });\n";
        assert!(hermes_dev_text(patch, HermesText::Patch).unwrap().contains("Promise.reject(new Error("));
        // The module of the package ends with its function: the code of `app/a.tsx` after it keeps the refusal.
        let code = format!(
            "{MODULE_SCOPE_MARKER}\n__rolldown_runtime__.createModuleHotContext(\"app/a.tsx\");\n{package}function load(name) {{ return import(name); }}\nexport {{}};\n"
        );
        let error = hermes_dev_text(&code, HermesText::Chunk).unwrap_err().to_string();
        assert!(error.contains("app/a.tsx: a dynamic import()"), "{error}");
    }

    /// Review 3, item 7: a chunk must have the marker, as its exact statement; a patch must not have it.
    #[test]
    fn the_marker_is_the_exact_statement_and_a_chunk_needs_it() {
        for code in [
            "var a = 1;\n",
            "globalThis.__ferrobase_module_scope__ = false;\nvar a = 1;\n",
            "globalThis.__ferrobase_module_scope__ += true;\n",
        ] {
            let error = hermes_dev_text(code, HermesText::Chunk).unwrap_err().to_string();
            assert!(error.contains("__ferrobase_module_scope__"), "{code}: {error}");
        }
        let error = hermes_dev_text(&format!("{MODULE_SCOPE_MARKER}\nvar a = 1;\n"), HermesText::Patch).unwrap_err().to_string();
        assert!(error.contains("__ferrobase_module_scope__"), "{error}");
    }

    /// Review 7, item 1 (it replaces Review 3, item 2): the step adds no strict mode to the module scope or a patch.
    #[test]
    fn the_module_scope_and_a_patch_add_no_strict_mode() {
        let runtime = rquickjs::Runtime::new().unwrap();
        let context = rquickjs::Context::full(&runtime).unwrap();
        let chunk = hermes_dev_text(
            &format!("{MODULE_SCOPE_MARKER}\nglobalThis.chunkStrict = (function () {{ return this === undefined; }})();\n"),
            HermesText::Chunk,
        )
        .unwrap();
        let patch =
            hermes_dev_text("globalThis.patchStrict = (function () { return this === undefined; })();\n", HermesText::Patch).unwrap();
        let result: String = context
            // An indirect eval for both texts: `Context::eval` of rquickjs runs its text in strict mode.
            .with(|ctx| {
                ctx.eval(format!(
                    "(0, eval)({});\n(0, eval)({});\n'' + chunkStrict + ' ' + patchStrict",
                    serde_json::Value::from(chunk),
                    serde_json::Value::from(patch)
                ))
            })
            .unwrap();
        // Review 7, item 1: as the production IIFE, which adds no strict mode.
        assert_eq!(result, "false false");
    }
}
