//! SWC passes that the native build needs: Flow strip, and block-scoping lowering for Hermes.
use swc_common::{sync::Lrc, FileName, Globals, Mark, SourceMap, GLOBALS};
use swc_ecma_ast::{EsVersion, Pass, Program};
use swc_ecma_codegen::{text_writer::JsWriter, Emitter};
use swc_ecma_parser::{parse_file_as_program, EsSyntax, FlowSyntax, Syntax, TsSyntax};
use swc_ecma_transforms_base::{fixer::fixer, hygiene::hygiene, resolver};

fn run(
    id: &str,
    code: &str,
    syntax: Syntax,
    minify: bool,
    passes: impl FnOnce(Lrc<SourceMap>, Mark, Mark) -> Box<dyn FnOnce(&mut Program)>,
) -> anyhow::Result<String> {
    // SWC's parser and passes read thread-local state (marks, the error handler), so all work runs inside both scopes.
    GLOBALS.set(&Globals::new(), || {
        let cm: Lrc<SourceMap> = Default::default();
        let handler = swc_common::errors::Handler::with_emitter_writer(Box::new(std::io::stderr()), Some(cm.clone()));
        let helpers = swc_ecma_transforms_base::helpers::Helpers::new(false);
        swc_common::errors::HANDLER.set(&handler, || {
            swc_ecma_transforms_base::helpers::HELPERS.set(&helpers, || {
                let fm = cm.new_source_file(FileName::Custom(id.to_string()).into(), code.to_string());
                let mut recovered = vec![];
                let mut program = parse_file_as_program(&fm, syntax, EsVersion::latest(), None, &mut recovered)
                    .map_err(|e| anyhow::anyhow!("{id}: parse error: {:?}", e.kind()))?;
                let unresolved = Mark::new();
                let top_level = Mark::new();
                resolver(unresolved, top_level, matches!(syntax, Syntax::Flow(_))).process(&mut program);
                passes(cm.clone(), unresolved, top_level)(&mut program);
                swc_ecma_transforms_base::helpers::inject_helpers(unresolved).process(&mut program);
                hygiene().process(&mut program);
                fixer(None).process(&mut program);
                let mut buf = vec![];
                {
                    let mut emitter = Emitter {
                        cfg: swc_ecma_codegen::Config::default().with_minify(minify),
                        cm: cm.clone(),
                        comments: None,
                        wr: JsWriter::new(cm.clone(), "\n", &mut buf, None),
                    };
                    emitter.emit_program(&program)?;
                }
                Ok(String::from_utf8(buf)?)
            })
        })
    })
}

/// Removes Flow types. JSX stays; Rolldown transforms it afterwards.
pub fn strip_flow(id: &str, code: &str) -> anyhow::Result<String> {
    let syntax =
        Syntax::Flow(FlowSyntax { jsx: true, all: true, enums: true, components: true, pattern_matching: true, ..Default::default() });
    run(id, code, syntax, false, |_, unresolved, top_level| {
        // `no_empty_export`: SWC otherwise adds `export {}` when it removes the last type import,
        // and that turns a CommonJS file (react-native/index.js) into an ES module.
        let config = swc_ecma_transforms_typescript::Config { no_empty_export: true, ..Default::default() };
        Box::new(move |program| swc_ecma_transforms_typescript::typescript(config, unresolved, top_level).process(program))
    })
}

/// Lowers `let`/`const` to `var` with a closure for each loop iteration.
/// Hermes gives a loop one binding, so a closure made in a loop reads the last value.
pub fn lower_block_scoping(id: &str, code: &str, minify: bool) -> anyhow::Result<String> {
    run(id, code, Syntax::Es(EsSyntax::default()), minify, |_, unresolved, _| {
        Box::new(move |program| swc_ecma_transforms_compat::es2015::block_scoping(unresolved).process(program))
    })
}

/// Runs the Reanimated worklets transform (`swc_react_native_worklets`, a Rust port of the official plugin).
pub fn worklets(id: &str, code: &str, plugin_version: &str) -> anyhow::Result<String> {
    use swc_react_native_worklets::{CommonOptions, Options, WorkletsOptions};
    let is_ts = id.ends_with(".ts") || id.ends_with(".tsx");
    let syntax = if is_ts {
        Syntax::Typescript(TsSyntax { tsx: id.ends_with(".tsx"), ..Default::default() })
    } else {
        Syntax::Es(EsSyntax { jsx: true, ..Default::default() })
    };
    let options = Options::Worklets(WorkletsOptions {
        common: CommonOptions { filename: Some(id.to_string()), is_release: true, ..Default::default() },
        plugin_version: plugin_version.to_string(),
        ..Default::default()
    });
    run(id, code, syntax, false, |cm, unresolved, top_level| {
        Box::new(move |program| {
            // The worklets pass lowers syntax inside each worklet and stops (unreachable) on a TypeScript node,
            // so types are removed first. JSX stays.
            if is_ts {
                let config = swc_ecma_transforms_typescript::Config { no_empty_export: true, ..Default::default() };
                swc_ecma_transforms_typescript::typescript(config, unresolved, top_level).process(program);
            }
            swc_react_native_worklets::worklets(cm, options).process(program);
        })
    })
}

/// Q1 (spike 2): view-config codegen with `swc_react_native_codegen`. Types stay in the output, as
/// Babel with only the syntax plugins leaves them, so that the two outputs can be compared.
pub fn codegen(id: &str, code: &str, reprint_only: bool) -> anyhow::Result<String> {
    use swc_ecma_parser::parse_file_as_module;
    use swc_ecma_visit::VisitMutWith;
    let syntax = if id.ends_with(".ts") {
        Syntax::Typescript(TsSyntax::default())
    } else {
        Syntax::Flow(FlowSyntax { all: true, ..Default::default() })
    };
    GLOBALS.set(&Globals::new(), || {
        let cm: Lrc<SourceMap> = Default::default();
        let fm = cm.new_source_file(FileName::Custom(id.to_string()).into(), code.to_string());
        let mut module = parse_file_as_module(&fm, syntax, EsVersion::latest(), None, &mut vec![])
            .map_err(|e| anyhow::anyhow!("{id}: parse error: {:?}", e.kind()))?;
        if !reprint_only {
            let mut visitor = swc_react_native_codegen::CodegenVisitor::new(
                cm.clone(),
                swc_react_native_codegen::CodegenOptions { filename: id.to_string() },
            );
            module.visit_mut_with(&mut visitor);
            visitor.into_result()?;
        }
        let mut buf = vec![];
        {
            let mut emitter = Emitter {
                cfg: swc_ecma_codegen::Config::default(),
                cm: cm.clone(),
                comments: None,
                wr: JsWriter::new(cm.clone(), "\n", &mut buf, None),
            };
            emitter.emit_module(&module)?;
        }
        Ok(String::from_utf8(buf)?)
    })
}
