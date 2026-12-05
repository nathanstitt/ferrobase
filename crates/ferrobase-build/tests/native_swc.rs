//! The SWC passes of the native build, on source text: the Flow strip and the block-scoping lowering.
//! No `node_modules` is needed.
use ferrobase_build::{BuildError, lower_block_scoping_for_tests, strip_flow_for_tests};

#[test]
fn flow_strip_removes_types_and_keeps_commonjs() {
    let out =
        strip_flow_for_tests("node_modules/react-native/x.js", "// @flow\nconst a: number = 1; module.exports = (a as any);").unwrap();
    assert!(!out.contains(": number"), "{out}");
    assert!(!out.contains(" as "), "{out}");
    // An `export {}` would turn the CommonJS file into an ES module.
    assert!(!out.contains("export {}"), "{out}");
    assert!(out.contains("module.exports"), "{out}");
}

#[test]
fn flow_strip_reads_match_and_component_syntax() {
    let out = strip_flow_for_tests("node_modules/react-native/c.js", "// @flow\ncomponent Foo(x: number) { return x }\n").unwrap();
    assert!(!out.contains(": number"), "{out}");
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
