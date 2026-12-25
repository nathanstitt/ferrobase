//! The SWC passes of the native build, on source text: the view-config codegen, the Flow strip, the
//! worklets transform, and the block-scoping and async lowering. No `node_modules` is needed: the worklets version
//! is an argument.
use crate::{hermes_vm, worklets};

use ferrobase_build::{
    BuildError, HermesCompiler, ReactCompilerReport, codegen_for_tests, hermes_compile_for_tests, is_codegen_spec_for_tests,
    lower_block_scoping_for_tests, native_compile_for_tests, native_module_for_tests, native_source_transforms_for_tests,
    native_step_texts_for_tests, needs_worklets_for_tests, strip_flow_for_tests, worklet_directives_for_tests, worklets_for_tests,
};
use ferrobase_react_compiler::{Options, Outlining};

/// The compiler's options in the native build.
const NATIVE: Options = Options { jsx_in_js: true, outlining: Outlining::Off };

/// A version of `react-native-worklets`, as its `package.json` gives it.
const WORKLETS_VERSION: &str = "0.5.1";

#[test]
fn flow_strip_removes_types_and_keeps_commonjs() {
    let out =
        strip_flow_for_tests("node_modules/react-native/x.js", "// @flow\nconst a: number = 1; module.exports = (a as any);").unwrap();
    assert!(!out.contains(": number"), "{out}");
    assert!(!out.contains(" as "), "{out}");
    assert!(out.contains("module.exports"), "{out}");
    // The type import makes the file a module. With the import removed, an `export {}` would turn the
    // CommonJS file into an ES module.
    let out =
        strip_flow_for_tests("node_modules/react-native/y.js", "// @flow\nimport type {T} from './t';\nmodule.exports = 1;\n").unwrap();
    assert!(!out.contains("import"), "{out}");
    assert!(!out.contains("export {"), "{out}");
    assert!(out.contains("module.exports = 1"), "{out}");
}

/// As Metro's Babel: a value import stays when the file uses its name in types only (React Native's `ScrollView.js`
/// imports `View` so), so the imported module runs as under Metro; an import of types only goes.
#[test]
fn flow_strip_removes_imports_as_babel_does() {
    let code = "// @flow\nimport View from '../View/View';\nimport {type A, B} from './ab';\nimport {type T, typeof U} from './types';\nimport typeof V from './v';\nimport './side';\ntype P = React.ElementRef<typeof View>;\nexport default (B: A);\n";
    let out = strip_flow_for_tests("node_modules/react-native/s.js", code).unwrap();
    for kept in ["import View from '../View/View'", "import { B } from './ab'", "import './side'"] {
        assert!(out.contains(kept), "{kept:?} is not in:\n{out}");
    }
    for gone in ["./types", "./v"] {
        assert!(!out.contains(gone), "{gone:?} is in:\n{out}");
    }
}

/// More import forms, each with Babel's result: a namespace import that types use only, a default import with a type
/// import beside it, `import typeof`, a side-effect import, an unused default import, and type-only re-exports.
#[test]
fn flow_strip_import_forms_follow_babel() {
    let code = "// @flow\nimport * as React from 'react';\nimport X, {type A} from './x';\nimport typeof T from './t';\nimport './side';\nimport Unused from './unused';\nexport type {E} from './e';\nexport {F} from './f';\nexport * from './all';\ntype P = React.Node;\nexport default (X: A);\n";
    let sources = ferrobase_build::flow_strip_sources_for_tests("node_modules/react-native/f.js", code).unwrap();
    assert_eq!(sources, ["react", "./x", "./side", "./unused", "./f", "./all"]);
    let out = strip_flow_for_tests("node_modules/react-native/f.js", code).unwrap();
    for kept in ["import * as React from 'react'", "import X from './x'", "import Unused from './unused'"] {
        assert!(out.contains(kept), "{kept:?} is not in:\n{out}");
    }
}

#[test]
fn flow_strip_reads_match_and_component_syntax() {
    let out = strip_flow_for_tests("node_modules/react-native/c.js", "// @flow\ncomponent Foo(x: number) { return x }\n").unwrap();
    assert!(!out.contains(": number"), "{out}");
    // The form of `react-native/src/private/renderer/events/ReactNativeResponder.js` (React Native 0.88).
    let code = "// @flow\nfunction relevant(topLevelType: string): boolean {\n  return match (topLevelType) {\n    | 'topTouchStart'\n    | 'topScroll' => true,\n    _ => false,\n  };\n}\nmodule.exports = relevant;\n";
    let out = strip_flow_for_tests("node_modules/react-native/m.js", code).unwrap();
    assert!(!out.contains("match ("), "{out}");
    assert!(!out.contains(": string"), "{out}");
    let runtime = rquickjs::Runtime::new().unwrap();
    let context = rquickjs::Context::full(&runtime).unwrap();
    let script = format!("var module = {{}};\n{out}\n[module.exports('topScroll'), module.exports('topLayout')].join()");
    let result: String = context.with(|ctx| ctx.eval(script)).unwrap();
    assert_eq!(result, "true,false");
}

#[test]
fn flow_strip_error_names_the_file() {
    let error = strip_flow_for_tests("node_modules/pkg/broken.js", "const = ;").unwrap_err();
    match &error {
        BuildError::NativeTransform { step, file, .. } => {
            assert_eq!(*step, "flow-strip");
            assert_eq!(file, "node_modules/pkg/broken.js");
        }
        other => panic!("expected NativeTransform, got {other:?}"),
    }
    assert_eq!(error.code(), "native_transform");
    assert!(error.to_string().contains("node_modules/pkg/broken.js"), "{error}");
}

/// A Flow enum member with no value has its own name as its value (Flow's rule, as Metro's
/// `babel-plugin-transform-flow-enums` gives it), not a number (TypeScript's rule).
#[test]
fn a_flow_enum_member_has_its_name_as_its_value() {
    let out = strip_flow_for_tests("node_modules/react-native/e.js", "// @flow\nenum E {A, B}\nexport const v = E.A\n").unwrap();
    assert!(!out.contains("= 0"), "{out}");
    assert!(out.contains("v = \"A\""), "{out}");
    let out = strip_flow_for_tests("node_modules/react-native/e.js", "// @flow\nenum E {A, B}\nmodule.exports = [E.A, E.B];\n").unwrap();
    let runtime = rquickjs::Runtime::new().unwrap();
    let context = rquickjs::Context::full(&runtime).unwrap();
    let script = format!("var module = {{}};\n{out}\nmodule.exports.join()");
    let result: String = context.with(|ctx| ctx.eval(script)).unwrap();
    assert_eq!(result, "A,B", "{out}");
}

/// The form of `react-native-blob-util` 0.25.1's `fs.js`: Flow types, no `@flow` comment.
const BLOB_LIKE: &str = "// import type {X} from './types'\nfunction addCode(code: string, error: Error): Error {\n  error.code = code;\n  return error;\n}\nfunction readFile(path: string, encoding?: string = 'utf8'): Promise<any> { return Promise.resolve(path + encoding) }\nimport type { Y } from './y'\nmodule.exports = { addCode, readFile }\n";

/// Metro's Babel strips Flow from every file, with no `@flow` comment needed: a script of `node_modules` whose Flow
/// parse holds Flow types gets the strip.
#[test]
fn a_node_modules_script_with_flow_and_no_flow_comment_gets_the_strip() {
    let out = native_module_for_tests("/a/node_modules/typed/fs.js", BLOB_LIKE, None).unwrap();
    let out = out.expect("the Flow types of the script are stripped");
    assert!(!out.contains(": string"), "{out}");
    assert!(!out.contains("Promise<any>"), "{out}");
    assert!(!out.contains("import type"), "{out}");
    assert!(out.contains("function addCode(code, error)"), "{out}");
}

/// A `node_modules` script with no Flow node keeps its bytes (`None`: the hook gives Rolldown the text that it read).
/// The type arguments of a call, a `new`, an `async` call and a tagged template (`f<T>(x)`) are types to SWC's Flow
/// parse, but plain JavaScript (two comparisons) to Babel in a file with no `@flow` comment: they are no Flow here.
/// `a ? (b) : c => c` is a conditional to both.
#[test]
fn a_node_modules_script_with_no_flow_keeps_its_bytes() {
    for (name, code) in [
        ("a.js", "export const a = 1 < 2;\n"),
        ("e.js", "export const e = <p/>\n"),
        ("call.js", "const f = 1, T = 2, x = 3;\nmodule.exports = f<T>(x);\n"),
        ("new.js", "function C() {}\nconst T = 1, x = 2;\nmodule.exports = new C<T>(x);\n"),
        ("async.js", "const async = 1, T = 2, x = 3;\nmodule.exports = async<T>(x);\n"),
        ("tag.js", "const tag = 1, T = 2;\nmodule.exports = tag<T>`s`;\n"),
        ("opt.js", "const a = { b: 1 }, T = 2, x = 3;\nmodule.exports = a?.b<T>(x);\n"),
        ("lines.js", "var a = 1, b = 2, c = 3, x;\nx = a < b >\n c;\nmodule.exports = x;\n"),
        ("opt2.js", "const a = { b: { c: 1 } }, T = 2, x = 3;\nmodule.exports = a?.b.c<T>(x);\n"),
        ("cond.js", "const a = 1, b = 2;\nmodule.exports = a ? (b) : c => c;\n"),
        ("m.mjs", "export const a = { b: 1 };\n"),
        ("c.cjs", "module.exports = { b: 1 };\n"),
    ] {
        let id = format!("/a/node_modules/plain/{name}");
        assert_eq!(native_module_for_tests(&id, code, None).unwrap(), None, "{name}");
    }
}

#[test]
fn a_flow_mjs_and_cjs_in_node_modules_get_the_strip() {
    for name in ["a.mjs", "a.cjs"] {
        let id = format!("/a/node_modules/typed/{name}");
        let out = native_module_for_tests(&id, "const a: number = 1;\nexport default a;\n", None).unwrap();
        let out = out.unwrap_or_else(|| panic!("{name}: the Flow types are stripped"));
        assert!(!out.contains(": number"), "{name}: {out}");
        assert!(out.contains("const a = 1"), "{name}: {out}");
    }
}

/// R7: a `node_modules` script with Flow, a worklet and no `@flow` comment gets the strip, then the worklets pass.
#[test]
fn a_flow_package_worklet_with_no_flow_comment_gets_the_strip_and_the_worklets_pass() {
    let code = "export function w(x: number) {\n'worklet';\nreturn x;\n}\n";
    let out = native_module_for_tests("/a/node_modules/fw/i.js", code, Some(WORKLETS_VERSION)).unwrap();
    let out = out.expect("the module is transformed");
    assert!(out.contains("__workletHash"), "{out}");
    assert!(!out.contains(": number"), "{out}");
}

/// `async <T>(x) => x` is a generic arrow to Babel with no `@flow` comment too (its Flow plugin reads it ungated).
#[test]
fn an_async_generic_arrow_is_flow() {
    for code in ["export const f = async <T>(x: T) => x;\n", "export const g = async <T>(x) => x;\n"] {
        let out = native_module_for_tests("/a/node_modules/generic/a.js", code, None).unwrap();
        let out = out.unwrap_or_else(|| panic!("{code}: the Flow types are stripped"));
        assert!(!out.contains("<T>"), "{code}: {out}");
        assert!(out.contains("async (x)=>x") || out.contains("async (x) => x"), "{code}: {out}");
    }
}

/// `a?.<T>(x)` is no plain JavaScript: Babel's Flow plugin reads `?.<` as type arguments with no `@flow` comment
/// (`@babel/parser` `parseSubscript`), so a file with it and no `@flow` comment gets the strip.
#[test]
fn an_optional_call_with_type_arguments_after_the_dot_is_flow() {
    let out = native_module_for_tests("/a/node_modules/optcall/a.js", "const a = null;\nmodule.exports = a?.<T>(1);\n", None).unwrap();
    let out = out.expect("the type arguments are stripped");
    assert!(!out.contains("<T>"), "{out}");
    assert!(out.contains("a?.(1)"), "{out}");
}

/// Type arguments of a call, an optional call, a `new`, a tagged template, a JSX element or an instantiation before a
/// line break (`x = a < b >\n c`) in a Flow file with no `@flow` comment: SWC's strip would keep a call (or `a`),
/// Babel reads comparisons (or fails), so no output is right and the build fails with the file and the place.
#[test]
fn type_arguments_in_a_flow_file_with_no_flow_comment_fail() {
    for code in [
        "const n: number = 1;\nx = a < b >\n c;\n",
        "const n: number = 1;\nmodule.exports = f<T>(n);\n",
        "const n: number = 1;\nmodule.exports = new Map<string, number>();\n",
        "const n: number = 1;\nmodule.exports = tag<T>`s`;\n",
        "const n: number = 1;\nmodule.exports = a?.b<T>(n);\n",
        "const n: number = 1;\nmodule.exports = a?.b.c<T>(n);\n",
        "const n: number = 1;\nmodule.exports = <C<T> />;\n",
    ] {
        let id = "/a/node_modules/typed-args/index.js";
        let error = native_module_for_tests(id, code, None).unwrap_err();
        match &error {
            BuildError::NativeTransform { step, file, .. } => {
                assert_eq!((*step, file.as_str()), ("flow-strip", "node_modules/typed-args/index.js"), "{code}");
            }
            other => panic!("{code}: expected NativeTransform, got {other:?}"),
        }
        let text = error.to_string();
        assert!(text.contains("node_modules/typed-args/index.js") && text.contains("line 2"), "{code}: {text}");
    }
}

/// A `declare` field is Flow, so a file with one and no `@flow` comment gets the strip, whose class-field rule refuses
/// it, as Metro's Flow strip does.
#[test]
fn a_declare_field_in_a_flow_file_with_no_flow_comment_fails() {
    let error =
        native_module_for_tests("/a/node_modules/declared/a.js", "class A { declare x: number }\nmodule.exports = A;\n", None).unwrap_err();
    let text = error.to_string();
    assert!(text.contains("`declare` class field") && text.contains("node_modules/declared/a.js"), "{text}");
}

/// A record of SWC's Flow parse, not of Babel: `type` or `declare` alone on a line before a declaration, and a class
/// member `declare` alone on a line before a field. Babel with no `@flow` comment reads a Flow declaration (and
/// refuses `declare var x = 2` and the `declare` field). SWC reads two statements (or two fields), or fails on
/// `declare\nvar x = 2`, so the build finds no Flow and the file keeps its bytes; the class's field `declare` has no
/// value, so the class-field rule of a plain script of `node_modules` removes it. A known difference; no real package
/// writes a keyword alone on a line.
#[test]
fn keyword_statements_on_two_lines_follow_the_swc_flow_parse() {
    for code in ["var type = 1, T;\ntype\nT = 1;\n", "var declare = 1, x;\ndeclare\nvar x = 2;\n"] {
        assert_eq!(native_module_for_tests("/a/node_modules/keywords/a.js", code, None).unwrap(), None, "{code}");
    }
    let class = native_module_for_tests("/a/node_modules/keywords/a.js", "class A { declare\n x = 1 }\n", None).unwrap();
    assert_eq!(class.as_deref(), Some("class A {\n    x = 1;\n}\n"));
}

/// App source keeps the rule of a `@flow` comment: Rolldown reports the file.
#[test]
fn an_app_script_with_flow_and_no_flow_comment_is_not_stripped() {
    assert_eq!(native_module_for_tests("/a/app/x.js", BLOB_LIKE, None).unwrap(), None);
}

/// A script that is neither JavaScript nor Flow keeps its text, and Rolldown reports its own parse error with the
/// file's name, not a `flow-strip` error.
#[test]
fn a_node_modules_script_that_is_broken_js_is_left_to_rolldown() {
    assert_eq!(native_module_for_tests("/a/node_modules/broken/x.js", "const = ;", None).unwrap(), None);
}

#[test]
fn block_scoping_gives_each_loop_turn_its_own_binding() {
    let out = lower_block_scoping_for_tests("var f=[];for(let i=0;i<2;i++){f.push(()=>i)}", false).unwrap();
    assert!(!out.contains("let"), "{out}");
    let runtime = rquickjs::Runtime::new().unwrap();
    let context = rquickjs::Context::full(&runtime).unwrap();
    let result: String = context.with(|ctx| ctx.eval(format!("{out}\nf.map(g=>g()).join()"))).unwrap();
    assert_eq!(result, "0,1");
}

#[test]
fn block_scoping_error_is_a_native_transform_error() {
    let error = lower_block_scoping_for_tests("for (let = ;", false).unwrap_err();
    assert!(matches!(error, BuildError::NativeTransform { step: "block-scoping", .. }), "{error:?}");
}

/// Async generators of each form (a declaration, `yield*` of another one, a method), with `for await` in async
/// functions, a plain async function, and the hard cases: an async arrow with `await` and one with `for await` inside
/// an async generator, a `break` out of `for await` (the generator's `finally` runs), a throw that the consumer
/// catches, `this` in a method generator and `arguments` in a function generator. Then async functions of the other
/// forms: an async arrow that reads `this` and `arguments` of its enclosing function, a class async method `m`, an async
/// method that calls `super`, and an async arrow with no parentheses.
const ASYNC_GENERATORS: &str = concat!(
    "async function* inner(){ yield 2; yield 3 }\n",
    "async function* numbers(){ yield 1; yield* inner() }\n",
    "const o = { async *gen(){ yield 4 } };\n",
    "async function plain(){ return 5 }\n",
    "async function* g(xs){ const f = async () => { await 0; return 10 }; for (const x of xs) yield await f() + x }\n",
    "async function* h(xs){ const sum = async () => { let t = 0; for await (const v of inner()) t += v; return t }; for (const x of xs) yield (await sum()) + x }\n",
    "async function* fin(){ try { yield 'a'; yield 'b' } finally { print('finally') } }\n",
    "async function* bad(){ yield 'x'; throw new Error('boom') }\n",
    "const obj = { k: 7, async *m(){ yield this.k } };\n",
    "async function* args(){ yield arguments.length; yield arguments[1] }\n",
    "function outer(){ const f = async () => { await 0; return this.k + arguments[0] }; return f() }\n",
    "class C { constructor(){ this.v = 30 } async m(){ await 0; return this.v } }\n",
    "class B { async base(){ return 40 } }\n",
    "class D extends B { async base(){ return (await super.base()) + 1 } }\n",
    "const inc = async x => (await x) + 1;\n",
    "async function main(){ const out=[];\n",
    " for await (const n of numbers()) out.push(n);\n",
    " for await (const n of o.gen()) out.push(n);\n",
    " out.push(await plain());\n",
    " for await (const n of g([1, 2])) out.push(n);\n",
    " for await (const n of h([1])) out.push(n);\n",
    " for await (const v of fin()) { out.push(v); break }\n",
    " try { for await (const v of bad()) out.push(v) } catch (e) { out.push(e.message) }\n",
    " for await (const v of obj.m()) out.push(v);\n",
    " for await (const v of args(8, 9)) out.push(v);\n",
    " out.push(await outer.call({ k: 20 }, 1));\n",
    " out.push(await new C().m());\n",
    " out.push(await new D().base());\n",
    " out.push(await inc(49));\n",
    " print(out.join(',')) }\n",
    "main().catch(e => print('error ' + e));\n",
);

/// G39: Hermes has no async generators, so the lowering for Hermes lowers them, and with them every async function, as
/// Metro's preset does (SWC's lowering of async generators alone leaves an async arrow inside one broken).
#[test]
fn the_hermes_lowering_lowers_async_functions_and_generators() {
    let out = lower_block_scoping_for_tests(ASYNC_GENERATORS, false).unwrap();
    assert!(!out.contains("async function"), "{out}");
    assert!(!out.contains("async ("), "{out}");
    assert!(!out.contains("async x =>"), "{out}");
    assert!(!out.contains("async x=>"), "{out}");
    assert!(!out.contains("async m("), "{out}");
    assert!(!out.contains("async base("), "{out}");
    assert!(!out.contains("async *"), "{out}");
    assert!(!out.contains("async*"), "{out}");
    assert!(out.contains("_wrap_async_generator"), "{out}");
}

/// G39: hermesc compiles the lowered text, and the Hermes VM runs it: the lowered generators give their values, in
/// order, to the lowered `for await`; `break` runs the generator's `finally`, a throw reaches the consumer, and `this`
/// and `arguments` are the generator's.
#[tokio::test]
async fn the_lowered_async_generators_run_in_hermes() {
    let out = lower_block_scoping_for_tests(ASYNC_GENERATORS, false).unwrap();
    let work = ferrobase_testlog::private_tempdir();
    let js = work.path().join("x.js");
    std::fs::write(&js, &out).unwrap();
    let hermesc = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/hermesc/hermesc");
    assert!(hermesc.is_file(), "no Hermes compiler at {}; run tools/build-hermesc.sh", hermesc.display());
    // The compile step of the production build, with its flags.
    if let Err(error) = hermes_compile_for_tests(&HermesCompiler { path: hermesc }, &js, &work.path().join("x.hbc")).await {
        panic!("hermesc failed: {error}");
    }
    let vm = hermes_vm::hermes_vm().expect("no Hermes VM at target/hermesc/hermes; run tools/build-hermesc.sh");
    let run = std::process::Command::new(&vm).arg(&js).output().unwrap();
    assert!(run.status.success(), "the Hermes VM failed: {}", String::from_utf8_lossy(&run.stderr));
    assert_eq!(String::from_utf8_lossy(&run.stdout).trim_end(), "finally\n1,2,3,4,5,11,12,6,a,x,boom,7,2,9,21,30,41,50");
}

#[test]
fn worklet_function_gets_its_workletized_form() {
    let out = worklets_for_tests("app/w.js", "function f(){'worklet';return 1}\nexport { f }\n", WORKLETS_VERSION).unwrap();
    assert!(out.contains("__workletHash"), "{out}");
    assert!(out.contains("__initData"), "{out}");
}

/// A worklet that throws a module-level `WorkletsError`. Worklets 0.4 to 0.8 register that name on the
/// UI runtime, so their plugin leaves it out of the worklet's closure; 0.9.1 and later keep it.
const BOUND_ERROR_WORKLET: &str =
    "const WorkletsError = function (m) { return new Error(m) };\nexport function f() {\n  'worklet';\n  throw WorkletsError('x');\n}\n";

#[test]
fn the_worklets_version_reaches_the_transform() {
    let old = worklets_for_tests("app/w.ts", BOUND_ERROR_WORKLET, "0.5.1").unwrap();
    assert!(old.contains("__workletHash"), "{old}");
    assert!(!old.contains("__closure"), "{old}");
    let new = worklets_for_tests("app/w.ts", BOUND_ERROR_WORKLET, "0.13.0").unwrap();
    assert!(new.contains("__workletHash"), "{new}");
    assert!(new.contains("__closure"), "{new}");
}

#[test]
fn worklets_reads_tsx() {
    let code =
        "export function f(x: number): number { 'worklet'; return x + 1 }\nexport const C = () => <View style={{ width: f(1) }} />\n";
    let out = worklets_for_tests("app/w.tsx", code, WORKLETS_VERSION).unwrap();
    assert!(out.contains("__workletHash"), "{out}");
    assert!(!out.contains(": number"), "{out}");
    // JSX stays: Rolldown transforms it afterwards.
    assert!(out.contains("<View"), "{out}");
    // The type strip adds no `export {}` when it removes the last type import of a CommonJS file.
    let out =
        worklets_for_tests("app/t.ts", "import type { T } from './t'\nconst a: T = 1\nmodule.exports = a\n", WORKLETS_VERSION).unwrap();
    assert!(!out.contains("export {"), "{out}");
    assert!(out.contains("module.exports = a"), "{out}");
    // An import that only types use goes, as `tsc` and Rolldown remove it.
    let code = "import { T } from './types'\nimport { v } from './values'\nexport function g(x: T): T { 'worklet'; return v(x) }\n";
    let out = worklets_for_tests("app/u.ts", code, WORKLETS_VERSION).unwrap();
    assert!(!out.contains("./types"), "{out}");
    assert!(out.contains("./values"), "{out}");
}

#[test]
fn worklets_error_names_the_file() {
    let error = worklets_for_tests("app/broken.tsx", "const = ;", WORKLETS_VERSION).unwrap_err();
    assert!(matches!(&error, BuildError::NativeTransform { step: "worklets", file, .. } if file == "app/broken.tsx"), "{error:?}");
}

#[test]
fn worklets_error_of_the_transform_has_its_message_and_place() {
    let error =
        worklets_for_tests("app/getter.js", "const a = 1;\nexport const o = { get g() { 'worklet'; return a } };\n", WORKLETS_VERSION)
            .unwrap_err();
    match &error {
        BuildError::NativeTransform { step, file, reason } => {
            assert_eq!(*step, "worklets");
            assert_eq!(file, "app/getter.js");
            assert!(reason.starts_with("line 2, column"), "{reason}");
            assert!(reason.contains("getter cannot be a worklet"), "{reason}");
        }
        other => panic!("expected NativeTransform, got {other:?}"),
    }
}

#[test]
fn needs_worklets_takes_app_code_and_the_worklets_packages() {
    assert!(needs_worklets_for_tests("/a/app/index.tsx", "function f(){'worklet'}"));
    assert!(needs_worklets_for_tests("/a/app/index.tsx", "import Animated from 'react-native-reanimated'"));
    assert!(needs_worklets_for_tests("/a/node_modules/react-native-reanimated/src/x.ts", "'worklet'"));
    assert!(needs_worklets_for_tests("/a/node_modules/react-native-worklets/src/x.js", "'worklet'"));
    assert!(!needs_worklets_for_tests("/a/app/index.tsx", "export const a = 1"));
    assert!(!needs_worklets_for_tests("/a/app/data.json", "\"worklet\""));
    assert!(needs_worklets_for_tests("/a/app/g.tsx", "Gesture.Tap().onEnd(() => go())"));
}

/// G43: a package other than Reanimated and worklets can ship worklets in source (react-native-gesture-handler's
/// hooks, a package of One's apps); the native build runs the pass on each script whose text has a worklet or an
/// auto-worklet position, except React and React Native themselves.
#[test]
fn needs_worklets_takes_a_package_that_ships_worklets() {
    assert!(needs_worklets_for_tests("/a/node_modules/other/index.js", "function f(){'worklet'}"));
    assert!(needs_worklets_for_tests("/a/node_modules/other/index.js", "require('react-native-reanimated')"));
    assert!(needs_worklets_for_tests(
        "/a/node_modules/react-native-gesture-handler/src/handlers/gestures/panGesture.ts",
        "function c(){ 'worklet'; }"
    ));
    assert!(needs_worklets_for_tests("/a/node_modules/lib/x.js", "Gesture.Pan().onUpdate((e) => go(e))"));
    assert!(needs_worklets_for_tests("/a/node_modules/lib/x.js", "R.usePanGesture({ onUpdate: (e) => go(e) })"));
    assert!(needs_worklets_for_tests("/a/node_modules/lib/x.mjs", "runOnUI(() => go())"));
    assert!(needs_worklets_for_tests("/a/node_modules/lib/x.cjs", "FadeIn.duration(1).withCallback(f)"));

    assert!(!needs_worklets_for_tests("/a/node_modules/lib/x.js", "input.onChange(v)"));
    assert!(!needs_worklets_for_tests("/a/node_modules/lib/x.js", "Gesture.Pan()"));
    assert!(!needs_worklets_for_tests("/a/node_modules/lib/x.js", "x.onUpdateAll()"));
    assert!(!needs_worklets_for_tests("/a/node_modules/lib/x.js", "withCallback(f)"));
    for package in ["react-native", "react", "react-dom", "@react-native/virtualized-lists", "react-native-web"] {
        let id = format!("/a/node_modules/{package}/Libraries/x.js");
        assert!(!needs_worklets_for_tests(&id, "'worklet'"), "{id}");
    }
    assert!(!needs_worklets_for_tests("/a/node_modules/lib/data.json", "worklet"));
    assert!(!needs_worklets_for_tests("/a/node_modules/lib/index.d.ts", "export declare function f(): void; // worklet"));
}

/// A small Flow component spec, in the form of React Native's own.
const FLOW_SPEC: &str = "// @flow strict-local
import type {ViewProps} from 'react-native/Libraries/Components/View/ViewPropTypes';
import type {HostComponent} from 'react-native';
import codegenNativeComponent from 'react-native/Libraries/Utilities/codegenNativeComponent';

type NativeProps = $ReadOnly<{|
  ...ViewProps,
  value?: boolean,
|}>;

export default (codegenNativeComponent<NativeProps>('ExampleSwitch'): HostComponent<NativeProps>);
";

#[test]
fn codegen_replaces_the_call_with_a_view_config() {
    let id = "node_modules/example/src/specs/ExampleSwitchNativeComponent.js";
    assert!(is_codegen_spec_for_tests(id, FLOW_SPEC));
    let out = codegen_for_tests(id, FLOW_SPEC).unwrap();
    assert!(out.contains("NativeComponentRegistry.get"), "{out}");
    assert!(out.contains("'ExampleSwitch'"), "{out}");
    assert!(!out.contains("codegenNativeComponent("), "{out}");
    // The output keeps its Flow types, and the Flow strip reads it.
    strip_flow_for_tests(id, &out).unwrap();
}

/// A Flow spec gets the codegen and the Flow strip in one pass (`codegen_and_strip_flow`), with Flow's enum rule: a
/// member with no value has its name as its value, in the production form and in the form with a map.
#[test]
fn a_flow_enum_in_a_flow_spec_has_its_names_as_values() {
    let id = "node_modules/example/src/specs/ExampleSwitchNativeComponent.js";
    let code = format!("{FLOW_SPEC}enum Mode {{On, Off}}\nexport const mode = Mode.On;\n");
    let (text, mapped) = native_step_texts_for_tests("codegen", id, &code, WORKLETS_VERSION).unwrap();
    assert_eq!(text, mapped);
    assert!(text.contains("NativeComponentRegistry.get"), "{text}");
    assert!(text.contains("mode = \"On\""), "{text}");
    assert!(!text.contains("= 0"), "{text}");
}

/// `flow_strip_sources` gives only the import and export-from sources after the strip, so it cannot carry an enum
/// value; it reads an enum (the strip's syntax) and keeps the sources around it.
#[test]
fn the_sources_after_the_strip_read_a_flow_enum() {
    let code = "// @flow\nimport type {T} from './t';\nimport {X} from './x';\nenum E {A, B}\nexport default ([X, E.A]: T);\n";
    let sources = ferrobase_build::flow_strip_sources_for_tests("node_modules/react-native/e.js", code).unwrap();
    assert_eq!(sources, ["./x"]);
}

#[test]
fn file_outside_ones_file_test_is_not_a_spec() {
    // Another file name, outside a `spec` or `specs` directory: Babel's preset takes it, One's test does not.
    assert!(!is_codegen_spec_for_tests("node_modules/example/src/ExampleSwitch.js", FLOW_SPEC));
    // The right name, but no call.
    assert!(!is_codegen_spec_for_tests("node_modules/example/src/ExampleNativeComponent.js", "export default 1;"));
    // Not a script.
    assert!(!is_codegen_spec_for_tests("node_modules/example/src/specs/notes.md", FLOW_SPEC));
    assert!(is_codegen_spec_for_tests("node_modules/example/src/ExampleNativeComponent.ts", "export default codegenNativeComponent('X');"));
    assert!(is_codegen_spec_for_tests("node_modules/example/spec/Example.tsx", FLOW_SPEC));
}

/// [`FLOW_SPEC`] with no `@flow` comment: Metro builds such a spec of a package (Babel's preset reads a
/// `.js` spec as Flow).
fn unmarked_flow_spec() -> String {
    FLOW_SPEC.lines().skip(1).map(|line| format!("{line}\n")).collect()
}

#[test]
fn flow_spec_without_flow_comment_gets_codegen_and_the_flow_strip() {
    let code = unmarked_flow_spec();
    assert!(!code.contains("@flow"));
    let ids = ["/app/node_modules/foo/src/specs/FooNativeComponent.js", "/app/src/specs/FooNativeComponent.js"];
    for id in ids {
        for worklets in [None, Some(WORKLETS_VERSION)] {
            let out = native_module_for_tests(id, &code, worklets).unwrap().expect("the spec is transformed");
            assert!(out.contains("NativeComponentRegistry.get"), "{id} {worklets:?}: {out}");
            assert!(!out.contains("codegenNativeComponent("), "{out}");
            for flow in ["import type", "$ReadOnly", "?: boolean", "HostComponent<"] {
                assert!(!out.contains(flow), "{id} {worklets:?}: {flow} stays in {out}");
            }
        }
    }
    // A TypeScript spec gets the codegen only: Rolldown removes its types.
    let out = native_module_for_tests("/app/node_modules/foo/src/specs/FooNativeComponent.ts", TS_SPEC, None).unwrap().unwrap();
    assert!(out.contains("NativeComponentRegistry.get"), "{out}");
    assert!(out.contains("interface NativeProps"), "{out}");
}

/// A small TypeScript component spec, with a non-null assertion that the Flow parser does not read.
const TS_SPEC: &str = "import type { ViewProps } from 'react-native';
import codegenNativeComponent from 'react-native/Libraries/Utilities/codegenNativeComponent';

interface NativeProps extends ViewProps {
  value?: boolean;
}

const name = ('ExampleToggle' as string | undefined)!;
void name;

export default codegenNativeComponent<NativeProps>('ExampleToggle');
";

#[test]
fn spec_names_and_calls_follow_ones_test() {
    // One (`@vxrn/compiler`): `/(?:NativeComponent\.[cm]?[jt]sx?$|[/\\]specs?[/\\])/` on the name and
    // `/codegenNativeComponent\s*[<(]/` on the code.
    let call = "export default codegenNativeComponent('X');";
    for ext in ["js", "jsx", "ts", "tsx", "mjs", "cjs", "mts", "cts"] {
        assert!(is_codegen_spec_for_tests(&format!("node_modules/a/src/XNativeComponent.{ext}"), call), "{ext}");
        assert!(is_codegen_spec_for_tests(&format!("node_modules/a/specs/X.{ext}"), call), "{ext}");
    }
    assert!(is_codegen_spec_for_tests("node_modules\\a\\spec\\X.ts", call));
    assert!(!is_codegen_spec_for_tests("node_modules/a/src/XNativeComponent.json", call));
    assert!(!is_codegen_spec_for_tests("node_modules/a/src/XNativeComponent.d", call));
    for code in [
        "export default codegenNativeComponent <P>('X');",
        "export default codegenNativeComponent\n<P>('X');",
        "export default codegenNativeComponent\t('X');",
        "export default codegenNativeComponent\r\n  ('X');",
    ] {
        assert!(is_codegen_spec_for_tests("node_modules/a/src/XNativeComponent.ts", code), "{code:?}");
    }
    assert!(!is_codegen_spec_for_tests("node_modules/a/src/XNativeComponent.ts", "codegenNativeComponent;\n"));
    assert!(!is_codegen_spec_for_tests("node_modules/a/src/XNativeComponent.ts", "codegenNativeComponentX('X')"));
}

#[test]
fn mts_and_cts_specs_are_typescript_and_mjs_cjs_specs_are_flow() {
    for ext in ["mts", "cts"] {
        let id = format!("node_modules/a/src/ExampleToggleNativeComponent.{ext}");
        let out = codegen_for_tests(&id, TS_SPEC).unwrap_or_else(|e| panic!("{ext}: {e}"));
        assert!(out.contains("NativeComponentRegistry.get"), "{out}");
    }
    for ext in ["mjs", "cjs"] {
        let id = format!("node_modules/a/src/ExampleSwitchNativeComponent.{ext}");
        let out = codegen_for_tests(&id, FLOW_SPEC).unwrap_or_else(|e| panic!("{ext}: {e}"));
        assert!(out.contains("NativeComponentRegistry.get"), "{out}");
    }
}

#[test]
fn codegen_error_names_the_file() {
    // A spec with no props type, as a package's compiled `lib/` has it: React Native's generator fails
    // too ("Could not find component config for native component").
    let id = "node_modules/example/lib/module/ExampleNativeComponent.js";
    let code = "import codegenNativeComponent from 'react-native/Libraries/Utilities/codegenNativeComponent';\nexport default codegenNativeComponent('X', {});\n";
    let error = codegen_for_tests(id, code).unwrap_err();
    match &error {
        BuildError::NativeTransform { step, file, .. } => {
            assert_eq!(*step, "codegen");
            assert_eq!(file, id);
        }
        other => panic!("expected NativeTransform, got {other:?}"),
    }
}

// React Compiler before the SWC passes: the transform hook of the native build on one module, with the step on.

/// The compiler's output of `source` (named `name`); the test fails when the compiler changed nothing.
fn compiled(name: &str, source: &str) -> String {
    let outcome = ferrobase_react_compiler::compile(&ferrobase_react_compiler::Input { name, source, map: false, options: NATIVE });
    let ferrobase_react_compiler::Outcome::Compiled { code, .. } = outcome else { panic!("not compiled: {outcome:?}") };
    code
}

/// The output of the native transform hook for the module `file` of a new empty app (the compiler step on), and
/// the step's report; `None` when no step changed the module.
fn hook(file: &str, code: &str, worklets: Option<&str>) -> (Option<String>, ReactCompilerReport) {
    let dir = ferrobase_testlog::private_tempdir();
    let app = dir.path().canonicalize().unwrap();
    let id = app.join(file).display().to_string();
    native_source_transforms_for_tests(&app, &id, code, worklets).unwrap()
}

/// The files that the step read.
fn read(report: &ReactCompilerReport) -> u64 {
    report.compiled_files + report.unchanged_files + report.already_compiled_files + report.failed_files
}

const BOX: &str = "import Animated, { useAnimatedStyle, useSharedValue } from 'react-native-reanimated'\nexport function Box({ size }: { size: number }) {\n    const width = useSharedValue(size)\n    const style = useAnimatedStyle(() => {\n        'worklet'\n        return { width: width.value }\n    })\n    return <Animated.View style={style} />\n}\n";

#[test]
fn the_worklets_transform_reads_the_output_of_react_compiler() {
    let code = compiled("app/box.tsx", BOX);
    assert!(code.contains("'worklet'") || code.contains("\"worklet\""), "the directive is gone: {code}");
    let out = worklets_for_tests("app/box.tsx", &code, "0.13.0").unwrap();
    assert!(out.contains("__workletHash"), "the worklet was not transformed: {out}");
    assert!(out.contains("_c("), "the memo cache is gone: {out}");
}

/// The worklet keeps its directive as the first statement of the function that reads the shared value, so the
/// worklets transform makes it a worklet with the closure `[width]`, in place: the factory is the argument of
/// `useAnimatedStyle`, as in the source (the compiler did not move the function into a `_temp` or a memo slot).
/// The worklets transform marks the worklet's body `"use no memo"`.
#[test]
fn a_worklet_keeps_its_directive_and_its_closure_through_the_hook() {
    let (out, report) = hook("app/box.tsx", BOX, Some("0.13.0"));
    let out = out.expect("the module is transformed");
    assert_eq!((report.compiled_files, report.skipped_functions), (1, 0), "{report:?}");
    assert!(out.contains("const $ = _c("), "the memo cache is gone: {out}");
    assert_eq!(out.matches("__workletHash =").count(), 1, "{out}");
    assert!(out.contains("const [width] = this.__closure;"), "the worklet lost its closure: {out}");
    assert!(out.contains("useAnimatedStyle(function boxTsx1Factory("), "the worklet is not in its place: {out}");
    assert!(!out.contains("_temp"), "{out}");
    assert!(!out.contains("'worklet'") && !out.contains("\"worklet\""), "a directive stays untransformed: {out}");
}

/// A worklet that reads no value of the component, and a callback of a Reanimated hook with no directive (the
/// worklets transform finds it by the hook): both stay worklets after the compiler.
#[test]
fn a_worklet_with_no_closure_and_an_auto_worklet_stay_worklets() {
    let source = "import Animated, { useAnimatedStyle, useSharedValue } from 'react-native-reanimated'\nexport function Fade({ size }: { size: number }) {\n    const width = useSharedValue(size)\n    const fixed = useAnimatedStyle(() => {\n        'worklet'\n        return { opacity: 0.5 }\n    })\n    const auto = useAnimatedStyle(() => ({ width: width.value }))\n    return <Animated.View style={[fixed, auto]} />\n}\n";
    let (out, report) = hook("app/fade.tsx", source, Some("0.13.0"));
    let out = out.expect("the module is transformed");
    assert_eq!((report.compiled_files, report.skipped_functions), (1, 0), "{report:?}");
    assert!(out.contains("_c("), "the memo cache is gone: {out}");
    assert_eq!(out.matches("__workletHash").count(), 2, "{out}");
    assert!(!out.contains("'worklet'") && !out.contains("\"worklet\""), "a directive stays untransformed: {out}");
}

/// A Flow file of the app (`@flow`) gets the Flow strip and not the compiler. In the wrong order (the strip
/// first), the compiler would read a file with no `@flow` comment and compile it.
#[test]
fn a_flow_file_of_the_app_gets_the_strip_and_not_the_compiler() {
    let source = "// @flow\nimport { Text } from 'react-native';\nexport function Legacy(props: {| label: string |}): React.Node {\n  const text = props.label + ' x';\n  return <Text>{text}</Text>;\n}\n";
    let (out, report) = hook("app/legacy.jsx", source, None);
    let out = out.expect("the module is stripped");
    assert_eq!(read(&report), 0, "the compiler read a Flow file: {report:?}");
    assert!(!out.contains("_c(") && !out.contains("{|"), "{out}");
    let stripped = strip_flow_for_tests("app/legacy.jsx", source).unwrap();
    assert!(!stripped.contains("@flow"), "the test needs a strip output with no @flow comment");
    let outcome = ferrobase_react_compiler::compile(&ferrobase_react_compiler::Input {
        name: "app/legacy.jsx",
        source: &stripped,
        map: false,
        options: NATIVE,
    });
    assert!(
        matches!(outcome, ferrobase_react_compiler::Outcome::Compiled { .. }),
        "the wrong order would compile it: {outcome:?}\n{stripped}"
    );
}

/// A Flow spec of the app with no `@flow` comment (Babel's preset reads a `.js` spec as Flow): the native build
/// reads it as Flow, so the compiler does not read it (its parser would refuse the Flow types, and the build would
/// give a `react_compiler_failed` warning for a file that builds).
#[test]
fn an_unmarked_flow_spec_of_the_app_is_not_compiled() {
    let code = unmarked_flow_spec();
    let (out, report) = hook("src/specs/FooNativeComponent.js", &code, None);
    let out = out.expect("the spec is transformed");
    assert_eq!((read(&report), report.failed_files), (0, 0), "{report:?}");
    assert!(out.contains("NativeComponentRegistry.get") && !out.contains("$ReadOnly"), "{out}");
    // The step's own test lets it through (no `@flow`), and the compiler's parser refuses it: the native gate is
    // what keeps it from the compiler.
    let dir = ferrobase_testlog::private_tempdir();
    let app = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(app.join("src/specs")).unwrap();
    std::fs::write(app.join("src/specs/FooNativeComponent.js"), &code).unwrap();
    let id = app.join("src/specs/FooNativeComponent.js").display().to_string();
    assert!(ferrobase_build::react_compiler_wants_for_tests(&app, &id).unwrap());
    let outcome = ferrobase_react_compiler::compile(&ferrobase_react_compiler::Input {
        name: "src/specs/FooNativeComponent.js",
        source: &code,
        map: false,
        options: NATIVE,
    });
    assert!(matches!(outcome, ferrobase_react_compiler::Outcome::Failed { .. }), "{outcome:?}");
}

/// A TypeScript spec of the app reaches the codegen as the app wrote it: the compiler reads it and changes nothing.
#[test]
fn a_typescript_spec_of_the_app_reaches_the_codegen_unchanged() {
    let (out, report) = hook("specs/FooNativeComponent.ts", TS_SPEC, None);
    assert_eq!((report.unchanged_files, read(&report)), (1, 1), "{report:?}");
    let expected = native_module_for_tests("/app/specs/FooNativeComponent.ts", TS_SPEC, None).unwrap();
    assert_eq!(out, expected);
}

/// A spec that also holds a component: the compiler, then the codegen of the compiler's output.
#[test]
fn a_spec_with_a_component_gets_the_compiler_then_the_codegen() {
    let source = format!(
        "{TS_SPEC}\nexport function Labelled({{ label }}: {{ label: string }}) {{\n    const text = `${{label}} x`\n    return <Text>{{text}}</Text>\n}}\n"
    );
    let id = "specs/FooNativeComponent.tsx";
    let (out, report) = hook(id, &source, Some("0.13.0"));
    let out = out.expect("the spec is transformed");
    assert_eq!(report.compiled_files, 1, "{report:?}");
    assert!(out.contains("_c(") && out.contains("NativeComponentRegistry.get"), "{out}");
    assert!(out.contains("interface NativeProps"), "the codegen's types stay for Rolldown: {out}");
}

/// A file of `node_modules` (React Native's own, Flow with no compiler) and a file of another package never reach
/// the compiler, also when the package's path has `.pnpm` in it.
#[test]
fn no_file_of_node_modules_reaches_the_compiler() {
    let component = "export function W({ label }: { label: string }) {\n    const text = `${label} x`\n    return <Text>{text}</Text>\n}\n";
    for file in [
        "node_modules/widgets/index.tsx",
        "node_modules/.pnpm/widgets@1.0.0/node_modules/widgets/index.tsx",
        "packages/notes/node_modules/widgets/index.tsx",
    ] {
        let (out, report) = hook(file, component, None);
        assert_eq!(read(&report), 0, "{file}: {report:?}");
        assert!(out.is_none(), "{file}");
    }
}

// The shapes in which the compiler changes the place of a worklet. Each runs through the native transform hook:
// the compiler's output alone (no worklets version: the codegen, strip and worklets do not apply), then the whole
// chain with the worklets transform of the e2e fixture's version.

/// The version of `react-native-worklets` of the e2e fixture (`e2e-native/fixture`).
const FIXTURE_WORKLETS: &str = "0.14.1";

/// The output of the whole hook for `source` (`app/<name>`): the compiler (after the `'worklet'` directives of the
/// native build) compiled the file and skipped no function, each `'worklet'` directive of its output is the first
/// statement of its function, and the worklets transform made `worklets` worklets, each closure name bound where
/// its factory is called, with no directive left over.
fn worklet_shape(name: &str, source: &str, worklets: usize) -> String {
    let file = format!("app/{name}");
    let dir = ferrobase_testlog::private_tempdir();
    let app = dir.path().canonicalize().unwrap();
    let id = app.join(&file).display().to_string();
    let (compiled, report) = native_compile_for_tests(&app, &id, source, Some(FIXTURE_WORKLETS)).unwrap();
    let compiled = compiled.unwrap_or_else(|| panic!("{name}: the compiler changed nothing"));
    assert_eq!((report.compiled_files, report.skipped_functions), (1, 0), "{name}: {report:?}");
    let misplaced = worklets::misplaced_directives(&compiled);
    assert!(misplaced.is_empty(), "{name}: {misplaced:?}\n{compiled}");
    let (out, _) = hook(&file, source, Some(FIXTURE_WORKLETS));
    let out = out.expect("the module is transformed");
    let found = worklets::check(&out);
    assert!(found.problems.is_empty(), "{name}: {:?}\n{out}", found.problems);
    assert_eq!(found.worklets, worklets, "{name}: the worklets\n{compiled}\n---\n{out}");
    println!("{name}: {} worklets, closures {:?}", found.worklets, found.closures);
    out
}

/// Fix round 3 of the review: a file that starts with a byte-order mark. SWC's source file drops the BOM, so an
/// offset of the directive pass is an offset in the text with no BOM; each insertion must land where it does in a
/// file with no BOM. Each case runs through `native::compile` and the whole hook; the worklet's code must be the
/// body that the app wrote (the Allman case: a wrong insertion gives `() =>\n 'worklet'; {…}`, valid code with an
/// arrow that returns the string).
#[test]
fn a_file_with_a_bom_gets_its_directives_in_place() {
    let body = |line_end: &str, before: &str, allman: bool| {
        let arrow = if allman { "() =>\n        {" } else { "() => {" };
        format!(
            "\u{feff}import Animated, {{ useAnimatedStyle, useSharedValue }} from 'react-native-reanimated'\n// {before}\nexport function Box({{ size }}: {{ size: number }}) {{\n    const width = useSharedValue(size)\n    const s = {arrow}\n        return {{ width: width.value }}\n    }}\n    const style = useAnimatedStyle(s)\n    return <Animated.View style={{style}} />\n}}\n"
        )
        .replace('\n', line_end)
    };
    let cases = [
        ("BOM", body("\n", "box", false)),
        ("BOM and CRLF", body("\r\n", "box", false)),
        ("BOM and multi-byte text before the insertion", body("\n", "Größe 😀 der Box", false)),
        ("BOM and Allman layout", body("\n", "box", true)),
        ("BOM, CRLF, multi-byte text and Allman layout", body("\r\n", "Größe 😀", true)),
    ];
    let failed: Vec<String> = cases
        .iter()
        .filter_map(|(what, source)| {
            let run = std::panic::catch_unwind(|| {
                let out = worklet_shape("box.tsx", source, 1);
                assert!(out.contains("width.value"), "the worklet lost its body:\n{out}");
                let code = out.split("code: \"").nth(1).unwrap_or_default();
                assert!(code.contains("width.value"), "the worklet's code is not the body that the app wrote:\n{out}");
            });
            run.err().map(|_| (*what).to_string())
        })
        .collect();
    assert!(failed.is_empty(), "{} of {} cases fail: {failed:#?}", failed.len(), cases.len());
}

/// An error place of an SWC step does not count a BOM (SWC's source file drops it), as with no BOM.
#[test]
fn an_swc_error_place_does_not_count_a_bom() {
    let source = "// @flow\nconst a = 1; const = 2\n";
    for step in [strip_flow_for_tests, |id: &str, code: &str| worklets_for_tests(id, code, FIXTURE_WORKLETS)] {
        let plain = step("app/a.js", source).unwrap_err().to_string();
        assert!(plain.contains("line 2, column"), "{plain}");
        assert_eq!(step("app/a.js", &format!("\u{feff}{source}")).unwrap_err().to_string(), plain);
    }
    let plain = worklet_directives_for_tests("app/a.js", "const a = 1; const = 2\n").unwrap_err().to_string();
    assert!(plain.contains("line 1, column 20"), "{plain}");
    assert_eq!(worklet_directives_for_tests("app/a.js", "\u{feff}const a = 1; const = 2\n").unwrap_err().to_string(), plain);
}

/// The report gives the places of the text that the app wrote: the directives that the native build inserts before
/// the compiler (here 2 on the line of the diagnostic, before it, and a BOM and a multi-byte character before them)
/// do not move a column. The report is the report of the same file with no pass (no worklets version).
#[test]
fn the_report_gives_places_in_the_text_that_the_app_wrote() {
    let source = "\u{feff}import { useRef } from 'react'\nimport Animated, { useAnimatedStyle, useSharedValue } from 'react-native-reanimated'\nexport function Bad() {\n    const sv = useSharedValue(0)\n    const renders = useRef(0)\n    const a = useAnimatedStyle(() => ({ w: sv.value })); const b = useAnimatedStyle(() => { return { h: sv.value } }); const é = 'ü'; renders.current += 1\n    return <Animated.View style={[a, b]}>{renders.current}{é}</Animated.View>\n}\n";
    let dir = ferrobase_testlog::private_tempdir();
    let app = dir.path().canonicalize().unwrap();
    let id = app.join("app/bad.tsx").display().to_string();
    let (_, plain) = native_compile_for_tests(&app, &id, source, None).unwrap();
    let (_, marked) = native_compile_for_tests(&app, &id, source, Some(FIXTURE_WORKLETS)).unwrap();
    assert_eq!(plain.skipped_functions, 1, "the test needs a skipped function: {plain:?}");
    let line = source.lines().nth(5).unwrap();
    let column = u32::try_from(line[..line.find("renders.current").unwrap()].chars().count()).unwrap() + 1;
    let diagnostic_columns: Vec<_> = plain.skipped[0].diagnostics.iter().filter(|d| d.line == 6).map(|d| d.column).collect();
    assert!(diagnostic_columns.contains(&column), "the test reads the column of the ref write: {column}, {plain:?}");
    assert_eq!((&marked.skipped, &marked.notes), (&plain.skipped, &plain.notes));
    let marked_text = worklet_directives_for_tests(&id, source).unwrap().unwrap();
    assert_eq!(marked_text.matches("'worklet';").count(), 2, "{marked_text}");
}

/// Point 1 of the review: a layout-animation callback that reads no value of the component. With function
/// outlining, the compiler moves it to a module-level `_temp`, and the worklets transform does not follow a name in
/// a `withCallback` argument: the callback would run on the UI thread as a plain function.
#[test]
fn a_layout_animation_callback_stays_a_worklet() {
    let free = "import Animated, { FadeIn } from 'react-native-reanimated'\nexport function Enter({ label }: { label: string }) {\n    return (\n        <Animated.View entering={FadeIn.withCallback((finished) => {\n            console.log(finished)\n        })}>\n            {label}\n        </Animated.View>\n    )\n}\n";
    let out = worklet_shape("enter.tsx", free, 1);
    assert!(!out.contains("_temp"), "{out}");
    assert!(out.contains("FadeIn.withCallback(function enterTsx1Factory("), "{out}");
    let closed = "import Animated, { FadeIn } from 'react-native-reanimated'\nexport function Enter({ label, onDone }: { label: string; onDone: (f: boolean) => void }) {\n    return (\n        <Animated.View entering={FadeIn.withCallback((finished) => {\n            onDone(finished)\n        })}>\n            {label}\n        </Animated.View>\n    )\n}\n";
    let out = worklet_shape("enter.tsx", closed, 1);
    let closures = worklets::check(&out).closures;
    assert!(closures.len() == 1 && closures[0].iter().any(|name| name == "onDone"), "{closures:?}\n{out}");
}

/// The copy of the transform's auto-worklet detection (`src/native/worklet_sites.rs`) against the real transform:
/// for each input, the number of functions that the pass marks, and the transform's output on the marked text is
/// its output on the source (the transform marks the same functions itself). A case that the pass marks wrongly
/// gives another output: a function that the transform would not make a worklet becomes one, or the reverse.
#[test]
fn worklet_directives_match_the_transform() {
    let head = "import { useAnimatedStyle, useDerivedValue, useAnimatedReaction, useAnimatedScrollHandler, withTiming, runOnUI, FadeIn } from 'react-native-reanimated'\nimport { Gesture } from 'react-native-gesture-handler'\n";
    for (what, body, marks) in DIRECTIVE_CASES {
        for name in ["app/case.tsx", "app/case.js"] {
            // The TypeScript cases are not JavaScript.
            if name.ends_with(".js") && (what.contains("typed") || what.contains("TypeScript")) {
                continue;
            }
            let directive = if what.contains("file directive") { "'worklet'\n" } else { "" };
            let source = format!("{directive}{head}{body}\n");
            let marked = worklet_directives_for_tests(name, &source).unwrap();
            let Some(marked) = marked else {
                assert_eq!(*marks, 0, "{what} ({name}): the pass marked nothing");
                continue;
            };
            assert_eq!(marked.matches("'worklet';").count(), *marks, "{what} ({name}):\n{marked}");
            // An error of the transform (a spread in an object hook) is the same error on the marked text.
            let transform = |code: &str| worklets_for_tests(name, code, FIXTURE_WORKLETS).map_err(|e| e.to_string());
            let (transformed, after_marks) = (transform(&source), transform(&marked));
            assert_eq!(after_marks, transformed, "{what} ({name}):\n{marked}");
            assert_eq!(transformed.is_err(), what.contains("error"), "{what} ({name}): {transformed:?}");
        }
    }
}

/// The gate of the worklets pass (`needs_worklets`) takes each position that the transform marks, in a package
/// with no import that names Reanimated (the body alone, with no `head`): a file that it refused would keep raw
/// worklets.
#[test]
fn the_gate_takes_each_case_of_the_directive_table() {
    for (what, body, marks) in DIRECTIVE_CASES {
        if *marks > 0 {
            assert!(needs_worklets_for_tests("/a/node_modules/lib/case.tsx", body), "{what}: {body}");
        }
    }
}

/// The inputs of `worklet_directives_match_the_transform`: `(what, body, number of functions marked)`.
const DIRECTIVE_CASES: &[(&str, &str, usize)] = &[
    ("hook, block", "useAnimatedStyle(() => { return { w: sv.value } })", 1),
    ("hook, expression", "useAnimatedStyle(() => ({ w: sv.value }))", 1),
    ("hook, function expression", "useAnimatedStyle(function () { return {} })", 1),
    ("hook, const", "const s = () => { return {} }\nuseAnimatedStyle(s)", 1),
    ("hook, typed const", "const s: (x?: number) => object = (x) => { return {} }\nuseAnimatedStyle(s)", 1),
    ("hook, function declaration", "function s() { return 1 }\nuseDerivedValue(s)", 1),
    ("hook, rebound", "let s\ns = () => { return {} }\nuseAnimatedStyle(s)", 1),
    ("hook, rebound twice", "let s\ns = () => { return 1 }\ns = () => { return 2 }\nuseAnimatedStyle(s)", 1),
    ("hook, hand-written worklet", "const s = () => { return {} }\ns.__workletHash = 1\nuseAnimatedStyle(s)", 0),
    ("hook, optional chain", "api?.useAnimatedStyle(() => { return {} })", 0),
    ("hook, member", "R.useAnimatedStyle(() => { return {} })", 1),
    ("hook, TypeScript assertion", "useDerivedValue(() => sv.value as number)", 1),
    ("hook, nested", "useAnimatedStyle(() => { runOnUI(() => { go() })(); return {} })", 2),
    ("hook, directive already", "useAnimatedStyle(() => { 'worklet'; return {} })", 0),
    ("withTiming, callback position", "withTiming(1, {}, (done) => { go(done) })", 1),
    ("withTiming, not a callback position", "withTiming(1, (done) => { go(done) })", 0),
    ("reaction, two positions", "useAnimatedReaction(() => sv.value, (v) => { go(v) })", 2),
    ("object hook", "useAnimatedScrollHandler({ onScroll: (e) => { go(e) }, onBeginDrag(e) { go(e) } })", 2),
    ("object hook, shorthand", "const onScroll = (e) => { go(e) }\nuseAnimatedScrollHandler({ onScroll })", 1),
    ("gesture", "Gesture.Pan().onUpdate((e) => { go(e) }).onEnd(function (e) { go(e) })", 2),
    ("gesture, const", "const end = () => { go() }\nGesture.Tap().onEnd(end)", 1),
    ("gesture, not a gesture", "Other.Pan().onUpdate((e) => { go(e) })", 0),
    ("layout animation", "FadeIn.duration(ms).withCallback((f) => { go(f) })", 1),
    ("layout animation, new", "new FadeIn().withCallback((f) => go(f))", 1),
    ("layout animation, const (no follow)", "const cb = (f) => { go(f) }\nFadeIn.withCallback(cb)", 0),
    ("layout animation, not an animation", "Other.withCallback((f) => { go(f) })", 0),
    ("no position", "const f = () => { go() }\nf()", 0),
    // Fix round 3: the kinds that the first table lacked.
    ("scheduleOnUI", "scheduleOnUI(() => { go() })", 1),
    ("runOnRuntime, index 1", "runOnRuntime(rt, () => { go() })", 1),
    ("runOnRuntimeSync, index 1", "runOnRuntimeSync(rt, () => { go() })", 1),
    ("runOnRuntimeAsync, index 1", "runOnRuntimeAsync(rt, () => { go() })", 1),
    ("scheduleOnRuntime, index 1", "scheduleOnRuntime(rt, () => { go() })", 1),
    ("runOnRuntimeSyncWithId, index 1", "runOnRuntimeSyncWithId(id, () => { go() })", 1),
    ("scheduleOnRuntimeWithId, index 1", "scheduleOnRuntimeWithId(id, () => { go() })", 1),
    ("runOnRuntime, index 0 is no position", "runOnRuntime(() => { go() })", 0),
    ("withSpring", "withSpring(1, {}, (done) => { go(done) })", 1),
    ("withDecay", "withDecay({}, (done) => { go(done) })", 1),
    ("withRepeat", "withRepeat(a, 2, true, (done) => { go(done) })", 1),
    ("object hook, object in a variable", "const handlers = { onScroll: (e) => { go(e) } }\nuseAnimatedScrollHandler(handlers)", 1),
    ("object hook, a name as a value", "const h = (e) => { go(e) }\nuseAnimatedScrollHandler({ onScroll: h })", 1),
    (
        "object hook, getter and setter (the transform's error)",
        "useAnimatedScrollHandler({ get onScroll() { return 1 }, set onEnd(v) { go(v) } })",
        2,
    ),
    ("object hook, spread (the transform's error)", "useAnimatedScrollHandler({ ...other, onScroll: (e) => { go(e) } })", 1),
    ("async function", "useAnimatedStyle(async () => { return {} })", 1),
    ("generator function", "runOnUI(function* () { yield 1 })", 1),
    ("default parameter", "useAnimatedStyle((a = 1) => { return { a } })", 1),
    ("destructured parameter", "Gesture.Pan().onUpdate(({ x, y: [z] }) => { go(x, z) })", 1),
    ("generic arrow, TypeScript", "useDerivedValue(<T,>(x?: T) => 1)", 1),
    ("comments around the arrow", "useAnimatedStyle(() /* a */ => /* b */ ({ w: 1 }) /* c */)", 1),
    ("sequence body", "useDerivedValue(() => (go(), 1))", 1),
    ("Gesture.Simultaneous", "Gesture.Simultaneous(a, b).onEnd(() => { go() })", 1),
    ("gesture chain in a variable (no position)", "const pan = Gesture.Pan()\npan.onUpdate(() => { go() })", 0),
    ("sequence callee", "(0, useAnimatedStyle)(() => { return {} })", 1),
    ("file directive", "function helper() { return 1 }\nuseAnimatedStyle(() => { return {} })", 1),
];

/// With the directives, a callback that the compiler outlines (function outlining on, as the web build has it) is a
/// module-level worklet with no closure. The native build keeps outlining off all the same (see the report of fix
/// round 2): this test records what the transform makes of an outlined worklet.
#[test]
fn an_outlined_callback_with_its_directive_is_a_worklet() {
    let source = layout_component(
        "<Animated.View entering={FadeIn.withCallback((f) => {\n            console.log(f)\n        })}>\n            {label}\n        </Animated.View>",
    );
    let marked = worklet_directives_for_tests("app/enter.tsx", &source).unwrap().expect("the callback is marked");
    let options = Options { outlining: Outlining::On, ..NATIVE };
    let outcome =
        ferrobase_react_compiler::compile(&ferrobase_react_compiler::Input { name: "app/enter.tsx", source: &marked, map: false, options });
    let ferrobase_react_compiler::Outcome::Compiled { code, .. } = outcome else { panic!("{outcome:?}") };
    assert!(code.contains("withCallback(_temp)"), "the compiler did not outline the callback: {code}");
    assert!(worklets::misplaced_directives(&code).is_empty(), "{code}");
    let out = worklets_for_tests("app/enter.tsx", &code, FIXTURE_WORKLETS).unwrap();
    let found = worklets::check(&out);
    assert!(found.problems.is_empty(), "{:?}\n{out}", found.problems);
    assert_eq!(found.worklets, 1, "{out}");
    println!("{out}");
}

/// A layout-animation component of `jsx` (the props `ms`, `wait` and `onDone`).
fn layout_component(jsx: &str) -> String {
    format!(
        "import Animated, {{ FadeIn, FadeOut, LinearTransition }} from 'react-native-reanimated'\nexport function Enter({{ ms, wait, onDone, label }}: {{ ms: number; wait: number; onDone: (f: boolean) => void; label: string }}) {{\n    return (\n        {jsx}\n    )\n}}\n"
    )
}

/// Fix round 2 of the review: the layout-animation callback where the compiler gives the callback its own memo
/// scope (its closure is not the dependency of the call), so that it prints `t0 = (f) => …` and then
/// `….withCallback(t0)`. The worklets transform does not follow a name in a `withCallback` argument. Each
/// `withCallback` position: an animation name, a chain of builder calls, `new`, and `entering`, `exiting` and
/// `layout`.
#[test]
fn a_layout_animation_callback_in_its_own_memo_scope_stays_a_worklet() {
    let cases = [
        // The review's input: the callback's dependency is `onDone`, the call's is `ms`.
        ("entering={FadeIn.duration(ms).withCallback((f) => {\n            onDone(f)\n        })}", vec!["onDone"]),
        // Two chained builder calls with two other props.
        ("entering={FadeIn.duration(ms).delay(wait).withCallback((f) => {\n            onDone(f)\n        })}", vec!["onDone"]),
        // No closure, and the call has a dependency.
        ("entering={FadeIn.duration(ms).withCallback((f) => {\n            console.log(f)\n        })}", vec![]),
        ("exiting={FadeOut.duration(ms).withCallback((f) => {\n            onDone(f)\n        })}", vec!["onDone"]),
        ("layout={LinearTransition.duration(ms).withCallback((f) => {\n            onDone(f)\n        })}", vec!["onDone"]),
        ("entering={new FadeIn().duration(ms).withCallback((f) => {\n            onDone(f)\n        })}", vec!["onDone"]),
        // An expression body.
        ("entering={FadeIn.duration(ms).withCallback((f) => onDone(f))}", vec!["onDone"]),
    ];
    // Each case runs; the test lists every case that fails.
    let failed: Vec<&str> = cases
        .iter()
        .filter(|(props, names)| {
            let source = layout_component(&format!("<Animated.View {props}>\n            {{label}}\n        </Animated.View>"));
            let run = std::panic::catch_unwind(|| {
                let out = worklet_shape("enter.tsx", &source, 1);
                let closures = worklets::check(&out).closures;
                assert!(names.iter().all(|name| closures[0].iter().any(|c| c == name)), "{props}: {closures:?}\n{out}");
            });
            run.is_err()
        })
        .map(|(props, _)| *props)
        .collect();
    assert!(failed.is_empty(), "{} of {} cases fail: {failed:#?}", failed.len(), cases.len());
}

#[test]
fn a_gesture_callback_with_no_directive_stays_a_worklet() {
    let source = "import { Gesture, GestureDetector } from 'react-native-gesture-handler'\nimport Animated, { useSharedValue } from 'react-native-reanimated'\nexport function Pan() {\n    const sv = useSharedValue(0)\n    const pan = Gesture.Pan().onUpdate((e) => {\n        sv.value = e.x\n    })\n    return (\n        <GestureDetector gesture={pan}>\n            <Animated.View />\n        </GestureDetector>\n    )\n}\n";
    worklet_shape("pan.tsx", source, 1);
}

#[test]
fn a_worklet_in_a_memo_block_keeps_a_memoised_value_and_a_prop() {
    let source = "import { useMemo } from 'react'\nimport { Gesture, GestureDetector } from 'react-native-gesture-handler'\nimport Animated, { useSharedValue } from 'react-native-reanimated'\nexport function Tap({ size }: { size: number }) {\n    const sv = useSharedValue(0)\n    const factor = useMemo(() => ({ k: size * 2 }), [size])\n    const tap = Gesture.Tap().onEnd(() => {\n        'worklet'\n        sv.value = factor.k + size\n    })\n    return (\n        <GestureDetector gesture={tap}>\n            <Animated.View />\n        </GestureDetector>\n    )\n}\n";
    let out = worklet_shape("tap.tsx", source, 1);
    let closures = worklets::check(&out).closures;
    assert!(["sv", "factor", "size"].iter().all(|name| closures[0].iter().any(|c| c == name)), "{closures:?}\n{out}");
}

#[test]
fn a_derived_value_stays_a_worklet() {
    let source = "import Animated, { useAnimatedStyle, useDerivedValue, useSharedValue } from 'react-native-reanimated'\nexport function Double() {\n    const sv = useSharedValue(1)\n    const double = useDerivedValue(() => sv.value * 2)\n    const style = useAnimatedStyle(() => ({ width: double.value }))\n    return <Animated.View style={style} />\n}\n";
    worklet_shape("double.tsx", source, 2);
}

#[test]
fn run_on_ui_keeps_its_worklet() {
    let source = "import { Pressable } from 'react-native'\nimport { runOnUI, useSharedValue } from 'react-native-reanimated'\nexport function Push({ size }: { size: number }) {\n    const sv = useSharedValue(0)\n    return (\n        <Pressable\n            onPress={() => {\n                runOnUI(() => {\n                    'worklet'\n                    sv.value = size\n                })()\n            }}\n        />\n    )\n}\n";
    worklet_shape("push.tsx", source, 1);
}

#[test]
fn a_scroll_handler_object_keeps_its_worklet() {
    let source = "import Animated, { useAnimatedScrollHandler, useSharedValue } from 'react-native-reanimated'\nexport function List() {\n    const sv = useSharedValue(0)\n    const onScroll = useAnimatedScrollHandler({\n        onScroll: (e) => {\n            sv.value = e.contentOffset.y\n        },\n    })\n    return <Animated.ScrollView onScroll={onScroll} />\n}\n";
    worklet_shape("list.tsx", source, 1);
}

#[test]
fn a_worklet_that_reads_a_ref_and_one_that_calls_another_worklet() {
    let source = "import Animated, { measure, useAnimatedRef, useAnimatedStyle, useSharedValue } from 'react-native-reanimated'\nexport function Measured() {\n    const ref = useAnimatedRef<Animated.View>()\n    const sv = useSharedValue(1)\n    const double = (x: number) => {\n        'worklet'\n        return x * 2\n    }\n    const style = useAnimatedStyle(() => {\n        const box = measure(ref)\n        return { width: double(sv.value) + (box === null ? 0 : box.width) }\n    })\n    return <Animated.View ref={ref} style={style} />\n}\n";
    let out = worklet_shape("measured.tsx", source, 2);
    let closures = worklets::check(&out).closures;
    assert!(closures.iter().any(|c| ["ref", "double", "sv"].iter().all(|name| c.iter().any(|n| n == name))), "{closures:?}\n{out}");
}

/// Fact N6 (Task 7): each SWC step that also gives a map prints the same text as the production step, for each file of
/// `fixture-flow-strip-expected` (the Flow strip), of `fixture-codegen-expected` (the codegen, with the Flow strip for a
/// Flow spec), and for worklet samples. Needs the example's `node_modules` (`pnpm install --frozen-lockfile` in
/// `example/`).
#[test]
fn the_production_text_of_each_step_is_unchanged() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let modules = manifest.join("../../example/node_modules");
    assert!(modules.join("react-native").is_dir(), "run `pnpm install --frozen-lockfile` in example/");
    let same = |step: &str, id: &str, code: &str| {
        let (text, mapped) = native_step_texts_for_tests(step, id, code, WORKLETS_VERSION).unwrap_or_else(|e| panic!("{step} {id}: {e}"));
        assert_eq!(text, mapped, "{step} {id}: the mapped step prints another text");
    };
    let flow = std::fs::read_to_string(manifest.join("tests/fixture-flow-strip-expected/sources.txt")).unwrap();
    let flow_files: Vec<&str> = flow.lines().filter_map(|line| line.strip_prefix("== ")).collect();
    assert!(flow_files.len() > 400, "{} Flow files", flow_files.len());
    for file in flow_files {
        let code = std::fs::read_to_string(modules.join("react-native").join(file)).unwrap();
        same("flow-strip", &format!("node_modules/react-native/{file}"), &code);
    }
    let specs = std::fs::read_to_string(manifest.join("tests/fixture-codegen-expected/specs.txt")).unwrap();
    let mut checked = 0;
    for file in specs.lines().filter(|line| !line.is_empty()) {
        let code = std::fs::read_to_string(modules.join(file)).unwrap();
        let id = format!("node_modules/{file}");
        // A spec with no view config fails in both forms (its `.expected.err`); only the texts of a good codegen are compared.
        if native_step_texts_for_tests("codegen", &id, &code, WORKLETS_VERSION).is_ok() {
            same("codegen", &id, &code);
            checked += 1;
        }
    }
    assert!(checked > 100, "{checked} specs");
    for (id, code) in [("app/w.js", "function f(){'worklet';return 1}\nexport { f }\n"), ("app/b.js", BOUND_ERROR_WORKLET)] {
        same("worklets", id, code);
    }
    // A Flow file with a worklet: the strip, then the worklets pass, and the join of their maps.
    let flow_worklet = "// @flow\nexport function f(x: number): string {\n  'worklet';\n  return 'w' + x;\n}\n";
    let (text, _) = native_step_texts_for_tests("flow-worklets", "app/f.js", flow_worklet, WORKLETS_VERSION).unwrap();
    assert!(text.contains("__workletHash") && !text.contains(": number"), "{text}");
    same("flow-worklets", "app/f.js", flow_worklet);
}

/// The value of `module.exports` after `code` runs as CommonJS in QuickJS, as JSON.
fn run_commonjs(code: &str) -> String {
    let runtime = rquickjs::Runtime::new().unwrap();
    let context = rquickjs::Context::full(&runtime).unwrap();
    let script = format!("var module = {{}};\n{code}\nJSON.stringify(module.exports)");
    context.with(|ctx| ctx.eval::<String, _>(script)).unwrap_or_else(|e| panic!("{e:?}: {code}"))
}

/// A class whose parent sets `x`, and a field `x;` with no value in the child.
const PARENT_SET_FIELD: &str =
    "class B { constructor() { this.x = 1 } }\nclass A extends B { x; }\nmodule.exports = [new A().x, Object.keys(new A())];\n";

/// Metro's Babel removes a class field with no value in every file (`metro-field-check.md`: plain JS, `// @flow` and
/// `.ts`), so a value that the parent sets survives. The build matches it for a plain script of `node_modules` (with
/// the class-field rule of the Flow strip); app source keeps the standard field.
#[test]
fn a_field_with_no_value_in_a_node_modules_script_is_removed() {
    let out = native_module_for_tests("/a/node_modules/cls/a.js", PARENT_SET_FIELD, None).unwrap();
    let out = out.unwrap_or_else(|| PARENT_SET_FIELD.to_string());
    assert_eq!(run_commonjs(&out), "[1,[\"x\"]]", "{out}");
    assert!(out.contains("this.x = 1"), "{out}");
    for id in ["/a/node_modules/cls/a.mjs", "/a/node_modules/cls/a.cjs", "/a/node_modules/cls/a.jsx"] {
        let out = native_module_for_tests(id, PARENT_SET_FIELD, None).unwrap();
        assert!(out.as_deref().is_some_and(|out| !out.contains("x;")), "{id}: {out:?}");
    }
    // A computed key (Babel's `ClassProperty` too), a class expression, and a class inside a method of another class.
    let parent = "class B { constructor() { this.x = 1 } }\nconst k = 'x';\n";
    for (code, expected) in [
        (format!("{parent}class A extends B {{ [k]; }}\nmodule.exports = new A().x;\n"), "1"),
        (format!("{parent}const A = class extends B {{ x; }};\nmodule.exports = new A().x;\n"), "1"),
        (format!("{parent}class O {{ make() {{ return new (class extends B {{ x; }})() }} }}\nmodule.exports = new O().make().x;\n"), "1"),
    ] {
        let out = native_module_for_tests("/a/node_modules/cls/k.js", &code, None).unwrap().unwrap_or_else(|| code.clone());
        assert_eq!(run_commonjs(&out), expected, "{out}");
    }
}

/// App source keeps a field with no value, with its bytes; so does a TypeScript file of `node_modules` (Rolldown's
/// TypeScript transform reads it).
#[test]
fn a_field_with_no_value_outside_a_node_modules_script_keeps_its_bytes() {
    for id in ["/a/app/a.js", "/a/packages/p/a.js", "/a/node_modules/cls/a.ts"] {
        assert_eq!(native_module_for_tests(id, PARENT_SET_FIELD, None).unwrap(), None, "{id}");
    }
}

/// A field with a value (also `undefined`) stays, as in Metro: the file keeps its bytes.
#[test]
fn a_field_with_a_value_stays_in_a_node_modules_script() {
    let code = "class B { constructor() { this.x = 1 } }\nclass A extends B { x = undefined; }\nmodule.exports = new A().x;\n";
    assert_eq!(native_module_for_tests("/a/node_modules/cls/u.js", code, None).unwrap(), None);
}

/// A static field with no value goes too (Babel's `ClassProperty` visitor); a private field stays (not a
/// `ClassProperty`).
#[test]
fn a_static_field_goes_and_a_private_field_stays_in_a_node_modules_script() {
    let code = "class A { static y; #z; w; has(o) { return #z in o } }\nmodule.exports = [Object.hasOwn(A, 'y'), Object.keys(new A()), new A().has(new A())];\n";
    let out = native_module_for_tests("/a/node_modules/cls/s.js", code, None).unwrap().unwrap_or_else(|| code.to_string());
    assert_eq!(run_commonjs(&out), "[false,[],true]", "{out}");
    assert!(out.contains("#z;"), "{out}");
}

/// A plain script of `node_modules` with no field to remove keeps its bytes.
#[test]
fn a_node_modules_script_with_no_field_to_remove_keeps_its_bytes() {
    for code in [
        "class A { m() { return 1 } }\nmodule.exports = A;\n",
        "class A { #p; static q = 1; r = 2; }\nmodule.exports = A;\n",
        "export const klass = 'class'\n",
        "module.exports = class extends Object {}\n",
    ] {
        assert_eq!(native_module_for_tests("/a/node_modules/plain/k.js", code, None).unwrap(), None, "{code}");
    }
}

/// The field removal keeps the comments of the file, as Metro's Babel does: a `/*#__PURE__*/` mark (tree-shaking), a
/// `/*! */` and a `// @license` comment.
#[test]
fn the_field_removal_keeps_the_comments() {
    let code = "/*! lic */\n// @license x\nfunction f() { return 1 }\nexport const v = /*#__PURE__*/ f();\nexport class A { x; }\n";
    let out = native_module_for_tests("/a/node_modules/cls/c.js", code, None).unwrap().unwrap_or_else(|| code.to_string());
    for comment in ["/*! lic */", "// @license x", "/*#__PURE__*/"] {
        assert!(out.contains(comment), "{comment:?} is not in:\n{out}");
    }
    assert!(!out.contains("x;"), "{out}");
}

/// The form of the build that gives a map has the same text.
#[test]
fn the_field_removal_has_the_same_text_with_a_map() {
    let (text, mapped) =
        native_step_texts_for_tests("class-fields", "/a/node_modules/cls/a.js", PARENT_SET_FIELD, WORKLETS_VERSION).unwrap();
    assert_eq!(text, mapped);
    assert!(!text.contains("x;"), "{text}");
}

/// A shared value that a worklet writes and that render reads only through `useAnimatedStyle`: the compiler must not
/// read `sv.value` in render (a cached, stale read). Reanimated's types make `useSharedValue` give a mutable value
/// and `useAnimatedStyle` freeze its argument and give a frozen value that does not alias it
/// (`vendor/oxc_react_compiler/src/react_compiler_hir/globals.rs`, `get_reanimated_module_type`).
#[test]
fn a_shared_value_is_read_in_its_worklet_and_not_in_render() {
    let source = "import { Gesture, GestureDetector } from 'react-native-gesture-handler'\nimport Animated, { useAnimatedStyle, useSharedValue } from 'react-native-reanimated'\nexport function Counter() {\n    const sv = useSharedValue(0)\n    const tap = Gesture.Tap().onEnd(() => {\n        sv.value = sv.value + 1\n    })\n    const style = useAnimatedStyle(() => ({ opacity: sv.value / 10 }))\n    return (\n        <GestureDetector gesture={tap}>\n            <Animated.View style={style} />\n        </GestureDetector>\n    )\n}\n";
    let (compiled, _) = hook("app/counter.tsx", source, None);
    let compiled = compiled.expect("compiled");
    // Each read of `sv.value` is inside one of the two callbacks, as in the source.
    assert_eq!(compiled.matches("sv.value").count(), 3, "{compiled}");
    assert!(compiled.contains("useAnimatedStyle(() =>"), "the style callback moved: {compiled}");
    worklet_shape("counter.tsx", source, 2);
}
