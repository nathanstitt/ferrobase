//! The SWC passes of the native build: the Flow strip (React Native ships Flow source) and the
//! lowering of block scoping (Hermes gives a loop one binding for all its turns).
//!
//! Each pass parses the text, runs its transform and prints the result. SWC reports through a
//! thread-local handler; here it writes to nothing, and an error that it records fails the pass. A
//! parse error, also one that the parser recovered from, is a [`BuildError::NativeTransform`] that
//! names the step and the file.
use swc_common::{
    BytePos, FileName, GLOBALS, Globals, Mark, SourceMap, Span,
    errors::{HANDLER, Handler},
    sync::Lrc,
};
use swc_ecma_ast::{EsVersion, Pass};
use swc_ecma_codegen::{Emitter, text_writer::JsWriter};
use swc_ecma_parser::{EsSyntax, FlowSyntax, Syntax, parse_file_as_program};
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

/// Parses `code`, runs `pass` between SWC's resolver and its hygiene and fixer passes, and prints the program.
///
/// `file` is the file as the app shows it (`crate::sources::display`); it names the file in an error.
fn run(
    step: &'static str,
    file: &str,
    code: &str,
    syntax: Syntax,
    minify: bool,
    pass: impl FnOnce(Mark, Mark) -> Box<dyn Pass>,
) -> Result<String, BuildError> {
    let failed = |reason: String| BuildError::NativeTransform { step, file: file.to_string(), reason };
    // SWC's parser and passes read thread-local state (marks, the error handler, the helpers), so all
    // the work runs inside the three scopes.
    GLOBALS.set(&Globals::new(), || {
        let cm: Lrc<SourceMap> = Lrc::default();
        let handler = Handler::with_emitter_writer(Box::new(std::io::sink()), Some(cm.clone()));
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
                pass(unresolved, top_level).process(&mut program);
                inject_helpers(unresolved).process(&mut program);
                hygiene().process(&mut program);
                fixer(None).process(&mut program);
                if handler.has_errors() {
                    return Err(failed("the transform reported an error".into()));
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
    run(FLOW_STRIP, id, code, syntax, false, |unresolved, top_level| {
        // `no_empty_export`: SWC otherwise adds `export {}` when it removes the last type import, and
        // that turns a CommonJS file (react-native/index.js) into an ES module.
        let config = swc_ecma_transforms_typescript::Config { no_empty_export: true, ..Default::default() };
        Box::new(swc_ecma_transforms_typescript::typescript(config, unresolved, top_level))
    })
}

/// Lowers `let` and `const` to `var`, with a function for each loop turn where a closure captures the
/// binding. Hermes gives a loop one binding, so a closure made in a loop would read the last value.
///
/// # Errors
///
/// A [`BuildError::NativeTransform`] with the step `block-scoping` when `code` does not parse.
pub(crate) fn lower_block_scoping(code: &str, minify: bool) -> Result<String, BuildError> {
    run(BLOCK_SCOPING, BUNDLE_NAME, code, Syntax::Es(EsSyntax::default()), minify, |unresolved, _| {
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
