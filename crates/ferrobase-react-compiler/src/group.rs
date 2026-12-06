//! Groups the compiler's diagnostics by function. The compiler gives one flat list, with one diagnostic for
//! each problem (a function that reads a ref two times gives two), so the list holds no function boundary.
//! The unit of the compiler is a function at module level (a component or a hook); a function inside it
//! belongs to it. This module finds those units in the pristine program, and it reads their opt-out
//! directives: the compiler also compiles an opted-out function to report its problems (as the Babel
//! plugin does), but an opted-out function is not a skipped function.
use oxc_ast::ast::{ArrowFunctionBody, ArrowFunctionExpression, Directive, Function, Program, VariableDeclarator};
use oxc_ast_visit::{Visit, walk};
use oxc_diagnostics::{Diagnostics, LabeledSpan};
use oxc_semantic::ScopeFlags;

use crate::{CompilerDiagnostic, Skipped, place};

/// The directives that stop the compiler, at the top of a file or of a function.
const OPT_OUT: [&str; 2] = ["use no memo", "use no forget"];

/// A function at module level, with all the functions inside it.
struct Unit {
    name: Option<String>,
    start: u32,
    end: u32,
    /// The function's body has an opt-out directive.
    opts_out: bool,
}

#[derive(Default)]
struct Units {
    units: Vec<Unit>,
    depth: u32,
    /// The name of the variable whose value is being visited, at module level.
    pending_name: Option<String>,
}

impl Units {
    fn enter(&mut self, own_name: Option<&str>, start: u32, end: u32, directives: &[Directive<'_>]) {
        if self.depth == 0 {
            let name = own_name.map(str::to_string).or_else(|| self.pending_name.clone());
            self.units.push(Unit { name, start, end, opts_out: has_opt_out(directives) });
        }
        self.depth += 1;
    }
}

impl<'a> Visit<'a> for Units {
    fn visit_variable_declarator(&mut self, it: &VariableDeclarator<'a>) {
        if self.depth > 0 {
            walk::walk_variable_declarator(self, it);
            return;
        }
        let name = it.id.get_identifier_name().map(|name| name.as_str().to_string());
        let before = std::mem::replace(&mut self.pending_name, name);
        walk::walk_variable_declarator(self, it);
        self.pending_name = before;
    }

    fn visit_function(&mut self, it: &Function<'a>, flags: ScopeFlags) {
        let directives = it.body.as_ref().map_or(&[][..], |body| &body.directives[..]);
        self.enter(it.id.as_ref().map(|id| id.name.as_str()), it.span.start, it.span.end, directives);
        walk::walk_function(self, it, flags);
        self.depth -= 1;
    }

    fn visit_arrow_function_expression(&mut self, it: &ArrowFunctionExpression<'a>) {
        let directives = match &it.body {
            ArrowFunctionBody::FunctionBody(body) => &body.directives[..],
            _ => &[][..],
        };
        self.enter(None, it.span.start, it.span.end, directives);
        walk::walk_arrow_function_expression(self, it);
        self.depth -= 1;
    }
}

fn has_opt_out(directives: &[Directive<'_>]) -> bool {
    directives.iter().any(|d| OPT_OUT.contains(&d.expression.value.as_str()))
}

/// Whether the compiler's name test takes `name` as a component (`Hello`) or a hook (`useHello`).
fn is_component_or_hook_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.first().is_some_and(u8::is_ascii_uppercase)
        || (name.starts_with("use") && bytes.get(3).is_some_and(|c| c.is_ascii_uppercase() || c.is_ascii_digit()))
}

/// The skipped functions in source order, and the count of opted-out functions.
///
/// A diagnostic in an opted-out function, or anywhere in an opted-out file, is dropped. A diagnostic
/// outside each function, or with no place, is an entry of its own with no name. The count of opted-out
/// functions is: each module-level function with the directive in its body, and, in a file with the
/// directive at its top, each module-level function with a component or hook name.
pub(crate) fn group(source: &str, program: &Program<'_>, diagnostics: &Diagnostics) -> (Vec<Skipped>, usize) {
    let mut units = Units::default();
    units.visit_program(program);
    let units = units.units;
    let file_opts_out = has_opt_out(&program.directives);
    let opted_out =
        units.iter().filter(|unit| unit.opts_out || (file_opts_out && unit.name.as_deref().is_some_and(is_component_or_hook_name))).count();
    if file_opts_out {
        return (Vec::new(), opted_out);
    }

    // One entry for each unit that has a diagnostic, by the unit's index; then the entries with no unit.
    let mut by_unit: Vec<Option<Skipped>> = units.iter().map(|_| None).collect();
    let mut loose: Vec<Skipped> = Vec::new();
    for diagnostic in diagnostics.iter() {
        let offset = diagnostic.labels.first().map(LabeledSpan::offset);
        let (line, column) = offset.map_or((0, 0), |offset| place(source, offset));
        let found = CompilerDiagnostic { line, column, reason: diagnostic.message.to_string() };
        let unit = offset.and_then(|offset| units.iter().position(|unit| unit.start <= offset && offset < unit.end));
        match unit {
            Some(index) if units[index].opts_out => {}
            Some(index) => {
                let unit = &units[index];
                let (line, column) = place(source, unit.start);
                by_unit[index]
                    .get_or_insert_with(|| Skipped { line, column, name: unit.name.clone(), diagnostics: Vec::new() })
                    .diagnostics
                    .push(found);
            }
            None => loose.push(Skipped { line, column, name: None, diagnostics: vec![found] }),
        }
    }
    let mut skipped: Vec<Skipped> = by_unit.into_iter().flatten().chain(loose).collect();
    for entry in &mut skipped {
        entry.diagnostics.sort();
        entry.diagnostics.dedup();
    }
    skipped.sort();
    skipped.dedup();
    (skipped, opted_out)
}

#[cfg(test)]
mod tests {
    use oxc_allocator::Allocator;
    use oxc_diagnostics::{Diagnostics, OxcDiagnostic};
    use oxc_parser::Parser;
    use oxc_span::{SourceType, Span};

    use super::group;
    use crate::{CompilerDiagnostic, Skipped};

    #[test]
    fn a_diagnostic_outside_each_function_or_with_no_place_is_an_entry_with_no_name() {
        // The compiler gave no such diagnostic in a probe, so the list is made here.
        let source = "const one = 1\nexport function Hello() {\n    return <p>{one}</p>\n}\n";
        let allocator = Allocator::default();
        let program = Parser::new(&allocator, source, SourceType::tsx()).parse().program;
        let diagnostics: Diagnostics = vec![
            OxcDiagnostic::error("in the function").with_label(Span::new(47, 50)),
            OxcDiagnostic::error("at module level").with_label(Span::new(6, 9)),
            OxcDiagnostic::error("with no place"),
        ]
        .into();
        let at = |line, column, reason: &str| CompilerDiagnostic { line, column, reason: reason.to_string() };
        assert_eq!(
            group(source, &program, &diagnostics),
            (
                vec![
                    Skipped { line: 0, column: 0, name: None, diagnostics: vec![at(0, 0, "with no place")] },
                    Skipped { line: 1, column: 7, name: None, diagnostics: vec![at(1, 7, "at module level")] },
                    Skipped { line: 2, column: 8, name: Some("Hello".to_string()), diagnostics: vec![at(3, 8, "in the function")] },
                ],
                0
            )
        );
    }
}
