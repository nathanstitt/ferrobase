//! The SWC passes of the native build: the Flow strip (React Native ships Flow source), the
//! Reanimated worklets transform, and the lowering of block scoping (Hermes gives a loop one binding
//! for all its turns).
//!
//! Each pass parses the text, runs its transform and prints the result. SWC reports through a
//! thread-local handler; here it prints nothing, and the first error that it records fails the pass
//! with its message and place. A parse error, also one that the parser recovered from, is a
//! [`BuildError::NativeTransform`] that names the step and the file.
use std::sync::{Arc, Mutex, PoisonError};

use swc_common::{
    BytePos, FileName, GLOBALS, Globals, Mark, SourceMap, Span,
    errors::{DiagnosticBuilder, HANDLER, Handler},
    sync::Lrc,
};
use swc_ecma_ast::{EsVersion, Pass};
use swc_ecma_codegen::{Emitter, text_writer::JsWriter};
use swc_ecma_parser::{EsSyntax, FlowSyntax, Syntax, TsSyntax, parse_file_as_program};
use swc_ecma_transforms_base::{
    fixer::fixer,
    helpers::{HELPERS, Helpers, inject_helpers},
    hygiene::hygiene,
    resolver,
};

use crate::error::BuildError;

/// The step names of [`BuildError::NativeTransform`].
const FLOW_STRIP: &str = "flow-strip";
const BLOCK_SCOPING: &str = "block-scoping";
const WORKLETS: &str = "worklets";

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
                let mut program = parse_file_as_program(&source, syntax, EsVersion::latest(), None, &mut recovered)
                    .map_err(|e| failed(format!("{}{}", place(&cm, swc_common::Spanned::span(&e)), e.kind().msg())))?;
                if let Some(e) = recovered.first() {
                    return Err(failed(format!("{}{}", place(&cm, swc_common::Spanned::span(e)), e.kind().msg())));
                }
                let unresolved = Mark::new();
                let top_level = Mark::new();
                resolver(unresolved, top_level, matches!(syntax, Syntax::Flow(_))).process(&mut program);
                pass(cm.clone(), unresolved, top_level).process(&mut program);
                inject_helpers(unresolved).process(&mut program);
                hygiene().process(&mut program);
                fixer(None).process(&mut program);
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
    let syntax =
        Syntax::Flow(FlowSyntax { jsx: true, all: true, enums: true, components: true, pattern_matching: true, ..Default::default() });
    run(FLOW_STRIP, id, code, syntax, false, |_, unresolved, top_level| Box::new(strip_types(unresolved, top_level)))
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
    let is_ts = id.ends_with(".ts") || id.ends_with(".tsx");
    let syntax = if is_ts {
        Syntax::Typescript(TsSyntax { tsx: id.ends_with(".tsx"), ..Default::default() })
    } else {
        Syntax::Es(EsSyntax { jsx: true, ..Default::default() })
    };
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
}
