//! A second general guard of the compiler's output, for the class of defect that escaped two narrower rules of
//! `catch_capture.rs`: no memo block whose test is only the sentinel comparison
//! (`if ($[n] === Symbol.for("react.memo_cache_sentinel"))`) may read a catch parameter, or a variable that the same
//! catch body derives from one. Such a block keeps the value of the first render that ran it, and a later render with
//! another error shows the first one. The check reads the output's syntax tree, so it holds for any rule of the
//! crate that keeps such a function from the compiler.
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use ferrobase_react_compiler::{Input, Options, Outcome, Outlining, compile};
use oxc_allocator::Allocator;
use oxc_ast::ast::{CatchClause, IdentifierReference, IfStatement, VariableDeclarator};
use oxc_ast_visit::{Visit, walk};
use oxc_parser::Parser;
use oxc_span::{GetSpan, SourceType};

/// The reference corpus, the apps whose files the reference test reads, and the lab fixture of the build.
const ROOTS: [&str; 8] = [
    "crates/ferrobase-react-compiler/tests/corpus",
    "example/app",
    "example/lib",
    "e2e-native/fixture/app",
    "e2e-native/fixture/lib",
    "crates/ferrobase-build/tests/fixture-routes/app",
    "crates/ferrobase-build/tests/fixture-routes/lib",
    "crates/ferrobase-build/tests/fixture-react-compiler",
];

const SENTINEL: &str = "Symbol.for(\"react.memo_cache_sentinel\")";

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn files(root: &Path, found: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(root).unwrap_or_else(|e| panic!("{}: {e}", root.display())).flatten().collect();
    entries.sort_by_key(std::fs::DirEntry::path);
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            if entry.file_name() != "node_modules" {
                files(&path, found);
            }
        } else if path.extension().is_some_and(|e| ["ts", "tsx", "js", "jsx"].iter().any(|x| e == *x)) {
            found.push(path);
        }
    }
}

/// The names that a part of the tree reads or writes.
#[derive(Default)]
struct Uses(BTreeSet<String>);

impl<'a> Visit<'a> for Uses {
    fn visit_identifier_reference(&mut self, ident: &IdentifierReference<'a>) {
        self.0.insert(ident.name.to_string());
    }
}

/// The memo blocks of a catch body that test only the sentinel.
struct SentinelBlocks<'c> {
    code: &'c str,
    found: Vec<(u32, BTreeSet<String>)>,
}

impl<'a> Visit<'a> for SentinelBlocks<'_> {
    fn visit_if_statement(&mut self, it: &IfStatement<'a>) {
        let test = it.test.span().source_text(self.code);
        if test.contains(SENTINEL) && !test.contains("!==") && !test.contains("||") {
            let mut uses = Uses::default();
            uses.visit_statement(&it.consequent);
            self.found.push((it.span.start, uses.0));
        }
        walk::walk_if_statement(self, it);
    }
}

/// Each catch clause of the output, with its tainted names: the parameter's bindings, and each variable of the
/// catch body whose initial value reads a tainted name (to a fixed point).
struct Catches<'c> {
    code: &'c str,
    failures: Vec<String>,
}

impl<'a> Visit<'a> for Catches<'_> {
    fn visit_catch_clause(&mut self, clause: &CatchClause<'a>) {
        if let Some(parameter) = &clause.param {
            let mut tainted: BTreeSet<String> = parameter.pattern.get_binding_identifiers().iter().map(|b| b.name.to_string()).collect();
            let mut declarators = Vec::new();
            collect_declarators(&clause.body, &mut declarators);
            loop {
                let before = tainted.len();
                for (names, reads) in &declarators {
                    if reads.iter().any(|r| tainted.contains(r)) {
                        tainted.extend(names.iter().cloned());
                    }
                }
                if tainted.len() == before {
                    break;
                }
            }
            let mut blocks = SentinelBlocks { code: self.code, found: Vec::new() };
            blocks.visit_block_statement(&clause.body);
            for (start, uses) in blocks.found {
                let read: Vec<&String> = uses.intersection(&tainted).collect();
                if !read.is_empty() {
                    let line = self.code[..start as usize].matches('\n').count() + 1;
                    self.failures.push(format!("line {line}: a sentinel memo block reads {read:?}, a catch parameter or a value from one"));
                }
            }
        }
        walk::walk_catch_clause(self, clause);
    }
}

/// For each variable declarator below `body`: the names that it binds, and the names that its initial value reads.
fn collect_declarators(body: &oxc_ast::ast::BlockStatement<'_>, out: &mut Vec<(Vec<String>, BTreeSet<String>)>) {
    struct Collect<'o>(&'o mut Vec<(Vec<String>, BTreeSet<String>)>);
    impl<'a> Visit<'a> for Collect<'_> {
        fn visit_variable_declarator(&mut self, it: &VariableDeclarator<'a>) {
            let names = it.id.get_binding_identifiers().iter().map(|b| b.name.to_string()).collect();
            let mut uses = Uses::default();
            if let Some(init) = &it.init {
                uses.visit_expression(init);
            }
            self.0.push((names, uses.0));
            walk::walk_variable_declarator(self, it);
        }
    }
    Collect(out).visit_block_statement(body);
}

/// Each sentinel memo block of `code` that reads a catch parameter or a value from one.
fn stale_reads(name: &str, code: &str) -> Vec<String> {
    let allocator = Allocator::default();
    let source_type = SourceType::from_path(name).unwrap_or_default().with_jsx(true);
    let parsed = Parser::new(&allocator, code, source_type).parse();
    assert!(parsed.diagnostics.is_empty(), "{name}: {:?}\n{code}", parsed.diagnostics);
    let mut catches = Catches { code, failures: Vec::new() };
    catches.visit_program(&parsed.program);
    catches.failures
}

#[test]
fn no_sentinel_memo_block_reads_a_catch_parameter() {
    let mut found = Vec::new();
    for root in ROOTS {
        files(&repo().join(root), &mut found);
    }
    let options = Options { jsx_in_js: true, outlining: Outlining::On };
    let (mut compiled, mut failures) = (0, Vec::new());
    for path in &found {
        let name = path.strip_prefix(repo()).unwrap_or(path).to_string_lossy().into_owned();
        let source = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{name}: {e}"));
        let Outcome::Compiled { code, .. } = compile(&Input { name: &name, source: &source, map: false, options }) else {
            continue;
        };
        compiled += 1;
        failures.extend(stale_reads(&name, &code).into_iter().map(|f| format!("{name}: {f}")));
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert!(compiled >= 60, "only {compiled} of {} files were compiled", found.len());
}

/// The guard finds the shape of the defect in an output that the compiler gives with no rule (written by hand from
/// the port's output for a `useMemo` callback with a catch), through a `const` that the catch body derives from the
/// parameter; and it does not flag a block whose test reads the value.
#[test]
fn the_guard_finds_a_sentinel_block_that_reads_a_catch_parameter() {
    let stale = "export function useParsed(text) {\n\tconst $ = _c(1);\n\ttry {\n\t\treturn JSON.parse(text);\n\t} catch (t1) {\n\t\tconst e = t1;\n\t\tconst m = e.message;\n\t\tlet t2;\n\t\tif ($[0] === Symbol.for(\"react.memo_cache_sentinel\")) {\n\t\t\tt2 = { ok: false, error: m };\n\t\t\t$[0] = t2;\n\t\t} else {\n\t\t\tt2 = $[0];\n\t\t}\n\t\treturn t2;\n\t}\n}\n";
    assert_eq!(stale_reads("app/x.js", stale), [r#"line 9: a sentinel memo block reads ["m"], a catch parameter or a value from one"#]);
    let tested = stale.replace("$[0] === Symbol.for(\"react.memo_cache_sentinel\")", "$[0] !== m");
    assert!(stale_reads("app/x.js", &tested).is_empty());
}
