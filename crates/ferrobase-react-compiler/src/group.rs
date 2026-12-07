//! Groups the compiler's diagnostics by function. The compiler gives one flat list, with one diagnostic for
//! each problem (a function that reads a ref two times gives two), so the list holds no function boundary.
//!
//! The unit is a compile candidate (`candidates.rs`): a function that the compiler compiles, with the
//! functions inside it. Two kinds of diagnostic are in the list:
//! - The errors of a function that the compiler did not compile (a bail-out). They make a skipped entry.
//! - The port's events: it logs them and compiles the function all the same. In the client output mode, the
//!   only event of the port is the category `VoidUseMemo` (`pipeline.rs`, `log_errors_as_events`; its other
//!   events are for the lint mode). The port gives the category as the diagnostic's code
//!   (`ErrorCategory::matches`). They make a note.
//!
//! The reason of each diagnostic is `[ReactCompiler] <category>: <message>`: the port's message has no category
//! in it, and the category tells the user which rule of React the function breaks.
//!
//! The compiler also compiles an opted-out function, to report its problems as the Babel plugin does, and
//! leaves it as it is. An opted-out function is not a skipped function: its diagnostics are dropped.
use oxc_ast::ast::Program;
use oxc_diagnostics::{Diagnostics, LabeledSpan, OxcDiagnostic};
use oxc_react_compiler::ErrorCategory;

use crate::{
    CompilerDiagnostic, NO_REASON, Note, Skipped,
    candidates::{Candidate, OPT_OUT_DIRECTIVES, directive_is},
    catch_capture::Captured,
    place,
};

/// The reason of a diagnostic: `[ReactCompiler] <category>: <message>` when the port gives its category (the
/// diagnostic's code `react-compiler` / `<category>`), else the message.
fn reason(diagnostic: &OxcDiagnostic) -> String {
    let code = &diagnostic.code;
    match (code.scope.as_deref(), code.number.as_deref()) {
        (Some(CODE_SCOPE), Some(category)) => format!("[ReactCompiler] {category}: {}", diagnostic.message),
        _ => diagnostic.message.to_string(),
    }
}

/// The scope of the codes of the port's diagnostics (`ErrorCategory::CODE_SCOPE`, which is private).
const CODE_SCOPE: &str = "react-compiler";

/// The diagnostics of one file, by function.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Grouped {
    pub(crate) skipped: Vec<Skipped>,
    pub(crate) notes: Vec<Note>,
    pub(crate) opted_out: usize,
}

/// One list of entries: one for each candidate that has a diagnostic, and one for each diagnostic outside
/// each candidate.
struct Entries<'c> {
    candidates: &'c [Candidate],
    by_candidate: Vec<Option<Skipped>>,
    loose: Vec<Skipped>,
}

impl<'c> Entries<'c> {
    fn new(candidates: &'c [Candidate]) -> Self {
        Self { candidates, by_candidate: candidates.iter().map(|_| None).collect(), loose: Vec::new() }
    }

    fn add(&mut self, source: &str, candidate: Option<usize>, found: CompilerDiagnostic) {
        match candidate {
            Some(index) => {
                let unit = &self.candidates[index];
                let (line, column) = place(source, unit.start);
                self.by_candidate[index]
                    .get_or_insert_with(|| Skipped { line, column, name: unit.name.clone(), diagnostics: Vec::new() })
                    .diagnostics
                    .push(found);
            }
            None => self.loose.push(Skipped { line: found.line, column: found.column, name: None, diagnostics: vec![found] }),
        }
    }

    /// The entries in source order, each with its diagnostics in source order.
    fn finish(self) -> Vec<Skipped> {
        let mut entries: Vec<Skipped> = self.by_candidate.into_iter().flatten().chain(self.loose).collect();
        for entry in &mut entries {
            entry.diagnostics.sort();
            entry.diagnostics.dedup();
        }
        entries.sort();
        entries
    }
}

/// The file has an opt-out directive at its top.
pub(crate) fn file_opts_out(program: &Program<'_>) -> bool {
    program.directives.iter().any(|d| directive_is(d, OPT_OUT_DIRECTIVES))
}

/// The skipped functions, the notes and the count of opted-out functions of a file. `candidates` are the
/// candidates of the program that the compiler read, and `compiled` tells for each whether the output has it
/// compiled.
///
/// A file with an opt-out directive at its top does not come here: the compiler does not read it
/// ([`file_opts_out`]). A diagnostic outside each candidate, or with no place, is an entry of its own with no name. A
/// candidate that is not compiled, not opted out, and has no diagnostic is skipped with the reason [`NO_REASON`].
///
/// `declined` has, for each candidate, the catch parameter that keeps it from the compiler (`catch_capture.rs`): such
/// a candidate is skipped with that one diagnostic, and the compiler's diagnostics for it are dropped (the compiler
/// read it as opted out).
pub(crate) fn group(
    source: &str,
    candidates: &[Candidate],
    diagnostics: &Diagnostics,
    compiled: &[bool],
    declined: &[Option<Captured>],
) -> Grouped {
    let opted_out = candidates.iter().filter(|candidate| candidate.opts_out).count();
    let is_declined = |index: usize| !candidates[index].opts_out && declined.get(index).is_some_and(Option::is_some);

    let (mut skipped, mut notes) = (Entries::new(candidates), Entries::new(candidates));
    for (index, captured) in declined.iter().enumerate() {
        if let Some(captured) = captured.as_ref().filter(|_| is_declined(index)) {
            let (line, column) = place(source, captured.offset);
            skipped.add(source, Some(index), CompilerDiagnostic { line, column, reason: captured.reason() });
        }
    }
    for diagnostic in diagnostics.iter() {
        let offset = diagnostic.labels.first().map(LabeledSpan::offset);
        let candidate = offset.and_then(|offset| candidates.iter().position(|unit| unit.start <= offset && offset < unit.end));
        if candidate.is_some_and(|index| candidates[index].opts_out || is_declined(index)) {
            continue;
        }
        let (line, column) = offset.map_or((0, 0), |offset| place(source, offset));
        let found = CompilerDiagnostic { line, column, reason: reason(diagnostic) };
        let entries = if ErrorCategory::VoidUseMemo.matches(diagnostic) { &mut notes } else { &mut skipped };
        entries.add(source, candidate, found);
    }
    for (index, candidate) in candidates.iter().enumerate() {
        let silent = !candidate.opts_out && !compiled.get(index).copied().unwrap_or(false) && skipped.by_candidate[index].is_none();
        if silent {
            let (line, column) = place(source, candidate.start);
            skipped.add(source, Some(index), CompilerDiagnostic { line, column, reason: NO_REASON.to_string() });
        }
    }
    Grouped { skipped: skipped.finish(), notes: notes.finish(), opted_out }
}

#[cfg(test)]
mod tests {
    use oxc_allocator::Allocator;
    use oxc_diagnostics::{Diagnostics, OxcDiagnostic};
    use oxc_parser::Parser;
    use oxc_span::{SourceType, Span};

    use super::{Grouped, group};
    use crate::{CompilerDiagnostic, Skipped, candidates::candidates};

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
            OxcDiagnostic::warn("an event").with_error_code("react-compiler", "VoidUseMemo").with_label(Span::new(47, 50)),
            OxcDiagnostic::error("a rule").with_error_code("react-compiler", "Refs").with_label(Span::new(47, 50)),
        ]
        .into();
        let at = |line, column, reason: &str| CompilerDiagnostic { line, column, reason: reason.to_string() };
        let hello = |reasons: &[&str]| Skipped {
            line: 2,
            column: 8,
            name: Some("Hello".to_string()),
            diagnostics: reasons.iter().map(|reason| at(3, 8, reason)).collect(),
        };
        let candidates = candidates(&program);
        assert_eq!(
            group(source, &candidates, &diagnostics, &[false], &[None]),
            Grouped {
                skipped: vec![
                    Skipped { line: 0, column: 0, name: None, diagnostics: vec![at(0, 0, "with no place")] },
                    Skipped { line: 1, column: 7, name: None, diagnostics: vec![at(1, 7, "at module level")] },
                    hello(&["[ReactCompiler] Refs: a rule", "in the function"]),
                ],
                notes: vec![hello(&["[ReactCompiler] VoidUseMemo: an event"])],
                opted_out: 0,
            }
        );
    }
}
