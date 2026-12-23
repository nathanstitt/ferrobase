//! The Oxc pre-check of a plain script of `node_modules`: one Oxc parse of the text, as plain JavaScript with JSX,
//! decides for most such scripts that the Flow parse ([`super::swc::flow_finding`]) can find no Flow and that the
//! class-field rule ([`super::swc::strip_untyped_fields`]) has no field to remove. SWC parses only a script that the
//! pre-check does not clear, and the decisions and the bytes are those of the SWC path alone.
//!
//! Why the Flow result is the same: a script that Oxc parses as plain JavaScript has no annotation, cast, type
//! declaration or other Flow syntax that is no JavaScript. Where SWC's Flow parse reads such text with another meaning
//! (the forms A1-A9 of the plan), it finds only type arguments of a call, a `new`, an `async` call, a tagged template
//! or an instantiation (A1-A4), which do not count as Flow, or a conditional (A9). A5 (`async <T>(x) => y`) is no
//! plain JavaScript (an arrow is no operand of `>`), so Oxc does not clear it. The forms A6-A8, a variable named `as`
//! or `satisfies` (the `as` gap of `flow_finding`), the keywords of Flow's component, hook and match syntax and the name `type` in an import or export
//! specifier are found here, and SWC decides them. A script that SWC cannot parse is no Flow to SWC either. Why the
//! field result is the same: both predicates are [`super::swc::babel_removes_field`] on the same nodes of a
//! JavaScript program.
use std::cell::OnceCell;

use oxc::{
    allocator::Allocator,
    ast::ast::{
        CallExpression, ExportDefaultDeclaration, ExportDefaultDeclarationKind, ExportSpecifier, Expression, ExpressionStatement,
        IdentifierReference, ImportDefaultSpecifier, ImportSpecifier, ModuleExportName, PropertyDefinition, PropertyDefinitionType,
        PropertyKey,
    },
    ast_visit::{Visit, walk},
    parser::Parser,
    span::SourceType,
};

use super::swc::babel_removes_field;

/// The text of a script and what the Oxc pre-check finds in it, parsed at most once, on the first question.
pub(crate) struct ScriptText<'a> {
    code: &'a str,
    on: bool,
    facts: OnceCell<Option<Facts>>,
}

/// What one Oxc parse of a script finds. No `Facts` when Oxc does not parse it with no error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Facts {
    /// A form that SWC's Flow parse may read as Flow (see the module doc).
    may_be_flow: bool,
    /// A class field that Babel's class-field rule removes.
    removed_field: bool,
}

impl<'a> ScriptText<'a> {
    /// The script `code`, with the pre-check.
    pub(crate) fn new(code: &'a str) -> Self {
        Self { code, on: true, facts: OnceCell::new() }
    }

    /// The script `code` with no pre-check: each question goes to SWC (the reference of the tests).
    pub(crate) fn without_precheck(code: &'a str) -> Self {
        Self { code, on: false, facts: OnceCell::new() }
    }

    pub(crate) fn code(&self) -> &'a str {
        self.code
    }

    fn facts(&self) -> Option<Facts> {
        if !self.on {
            return None;
        }
        *self.facts.get_or_init(|| facts(self.code))
    }

    /// Whether the pre-check finds that SWC's Flow parse can find no Flow in the script.
    pub(crate) fn clears_flow(&self) -> bool {
        self.facts().is_some_and(|facts| !facts.may_be_flow)
    }

    /// Whether the pre-check finds that the script has no class field that the class-field rule removes.
    pub(crate) fn clears_fields(&self) -> bool {
        self.facts().is_some_and(|facts| !facts.removed_field)
    }
}

/// One Oxc parse of `code` as SWC's Flow parse reads its syntax: JSX in each extension, a module when the text has
/// module syntax, else a script. `None` when Oxc gives an error or stops.
fn facts(code: &str) -> Option<Facts> {
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, code, SourceType::unambiguous().with_jsx(true)).parse();
    if parsed.fatal_error || !parsed.diagnostics.is_empty() {
        return None;
    }
    let mut found = Found { code, facts: Facts { may_be_flow: false, removed_field: false } };
    found.visit_program(&parsed.program);
    Some(found.facts)
}

/// The words that start a Flow declaration (`type`, `opaque`, `interface`, `declare`) or Flow's component and hook
/// syntax: alone in an expression statement or after `export default`, the next line can make SWC read a declaration
/// (A6, A7).
const FLOW_WORDS: [&str; 6] = ["type", "opaque", "interface", "declare", "component", "hook"];

/// The visitor of [`facts`].
struct Found<'s> {
    code: &'s str,
    facts: Facts,
}

impl Found<'_> {
    /// The text of `code` from `at` (a byte offset of Oxc).
    fn from(&self, at: u32) -> &str {
        usize::try_from(at).ok().and_then(|at| self.code.get(at..)).unwrap_or_default()
    }
}

/// Whether a name of an import or export specifier is `type`, which SWC's Flow parse may read as a type-only specifier.
fn is_type_name(name: &ModuleExportName<'_>) -> bool {
    match name {
        ModuleExportName::IdentifierName(name) => name.name == "type",
        ModuleExportName::IdentifierReference(name) => name.name == "type",
        ModuleExportName::StringLiteral(_) => false,
    }
}

impl<'a> Visit<'a> for Found<'_> {
    // A6, A7 and the keywords of component and hook syntax: `type`, `declare`, ... alone as a statement.
    fn visit_expression_statement(&mut self, it: &ExpressionStatement<'a>) {
        if let Expression::Identifier(name) = &it.expression
            && FLOW_WORDS.contains(&name.name.as_str())
        {
            self.facts.may_be_flow = true;
        }
        walk::walk_expression_statement(self, it);
    }

    // The same words after `export default`: SWC reads `export default component` then a line break and
    // `Foo() renders Bar {}` as a component declaration with a type.
    fn visit_export_default_declaration(&mut self, it: &ExportDefaultDeclaration<'a>) {
        if let ExportDefaultDeclarationKind::Identifier(name) = &it.declaration
            && FLOW_WORDS.contains(&name.name.as_str())
        {
            self.facts.may_be_flow = true;
        }
        walk::walk_export_default_declaration(self, it);
    }

    // `x = a < b > as` then a line break: SWC reads an `as` cast of an instantiation (the known gap of `flow_finding`),
    // also for `a < b, c > as` and `a < b < c >> as`, which Oxc reads in other shapes. Any reference to a variable
    // named `as` or `satisfies` goes to SWC: packages almost never use these names.
    fn visit_identifier_reference(&mut self, it: &IdentifierReference<'a>) {
        self.facts.may_be_flow |= it.name == "as" || it.name == "satisfies";
    }

    // A call of `match` before a block: SWC's Flow parse reads Flow's match syntax.
    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        if matches!(&it.callee, Expression::Identifier(name) if name.name == "match")
            && self.from(it.span.end).trim_start().starts_with(['{', '/'])
        {
            self.facts.may_be_flow = true;
        }
        walk::walk_call_expression(self, it);
    }

    fn visit_import_specifier(&mut self, it: &ImportSpecifier<'a>) {
        self.facts.may_be_flow |= is_type_name(&it.imported) || it.local.name == "type";
        walk::walk_import_specifier(self, it);
    }

    fn visit_import_default_specifier(&mut self, it: &ImportDefaultSpecifier<'a>) {
        self.facts.may_be_flow |= it.local.name == "type";
        walk::walk_import_default_specifier(self, it);
    }

    fn visit_export_specifier(&mut self, it: &ExportSpecifier<'a>) {
        self.facts.may_be_flow |= is_type_name(&it.local) || is_type_name(&it.exported);
        walk::walk_export_specifier(self, it);
    }

    fn visit_property_definition(&mut self, it: &PropertyDefinition<'a>) {
        // A8: a field `declare` with no value, before a line break and a field.
        if it.value.is_none() && !it.computed && it.key.is_specific_id("declare") {
            self.facts.may_be_flow = true;
        }
        let public = it.r#type == PropertyDefinitionType::PropertyDefinition && !matches!(it.key, PropertyKey::PrivateIdentifier(_));
        self.facts.removed_field |= public && babel_removes_field(it.value.is_some(), !it.decorators.is_empty());
        walk::walk_property_definition(self, it);
    }
}

#[cfg(test)]
mod tests {
    use super::super::swc::{FlowFinding, flow_finding, has_untyped_field};
    use super::*;

    /// Plain JavaScript, also the forms that SWC's Flow parse reads as type arguments or a conditional (A1-A4, A9), is
    /// cleared; SWC's Flow parse finds no Flow in each.
    #[test]
    fn plain_javascript_and_the_forms_a1_to_a4_and_a9_are_cleared() {
        for code in [
            "export const a = 1 < 2;\n",
            "export const e = <p a={1} />\n",
            "module.exports = { b: 1 };\n",
            "const f = 1, T = 2, x = 3;\nmodule.exports = f<T>(x);\n",
            "function C() {}\nconst T = 1, x = 2;\nmodule.exports = new C<T>(x);\n",
            "const async = 1, T = 2, x = 3;\nmodule.exports = async<T>(x);\n",
            "const tag = 1, T = 2;\nmodule.exports = tag<T>`s`;\n",
            "const a = { b: 1 }, T = 1, x = 2;\nmodule.exports = a?.b<T>(x);\n",
            "var a = 1, b = 2, c = 3, x;\nx = a < b >\n c;\n",
            "const a = 1, b = 2;\nmodule.exports = a ? (b) : c => c;\n",
            "var a = 1, b = 2, c = 3, d = 4, e = 5, f = 6;\nmodule.exports = a ? b ? (c) : d => e : f;\n",
            "class A { m() {} static n() {} get g() { return 1 } }\n",
        ] {
            let script = ScriptText::new(code);
            assert!(script.clears_flow(), "{code}");
            assert_eq!(flow_finding("a.js", code), FlowFinding::None, "{code}");
        }
    }

    /// The forms that SWC's Flow parse may read as Flow (A5-A8, the `as` gap, the keywords of component, hook and match
    /// syntax, the name `type` in a specifier), and a script that Oxc does not parse, go to SWC.
    #[test]
    fn the_forms_a5_to_a8_and_a_failed_parse_go_to_swc() {
        // Plain JavaScript to Oxc: the visitor finds the form.
        for code in [
            "var type = 1, T;\ntype\nT = 1;\n",
            "var opaque = 1, type = 2, T;\nopaque\ntype\nT = 1;\n",
            "var declare = 1, x;\ndeclare\nvar x = 2;\n",
            "var declare = 1;\ndeclare\nfunction f() {}\n",
            "class A { declare\n x = 1 }\n",
            "class A { static declare\n x = 1 }\n",
            "var a = 1, b = 2, as = 3, c = 4, x;\nx = a < b > as\n c;\n",
            "var component = 1;\ncomponent\nFoo();\n",
            "var hook = 1;\nhook\nuseFoo();\n",
            "var match = (x) => x;\nmatch(1)\n{ }\n",
            "import type from './t';\nexport default type;\n",
            "import { type } from './t';\n",
            "import { type as t } from './t';\n",
            "var type = 1;\nexport { type };\n",
        ] {
            assert_eq!(facts(code).map(|facts| facts.may_be_flow), Some(true), "{code}");
            assert!(!ScriptText::new(code).clears_flow(), "{code}");
        }
        // No plain JavaScript to Oxc: A5 is a comparison with an arrow operand, and a JSX text holds no `>`, so a
        // generic arrow `<T>(x) => x` is never an element.
        for code in [
            "export const f = async <T>(x: T) => x;\n",
            "export const g = async <T>(x) => x;\n",
            "const e = <T>(x) => x</T>;\n",
            "const a: number = 1;\n",
            "const = ;\n",
        ] {
            assert_eq!(facts(code), None, "{code}");
            assert!(!ScriptText::new(code).clears_flow(), "{code}");
        }
    }

    /// `export default` before a word of Flow's declarations or of component and hook syntax: SWC's Flow parse reads a
    /// component declaration with `renders` as Flow, the other records give no Flow node to SWC. The pre-check leaves
    /// each to SWC. Other places of such a word (a block, a label, an `if` body) are expression statements, found by
    /// the rule of [`FLOW_WORDS`]; an initializer or an argument is no declaration to SWC.
    #[test]
    fn export_default_of_a_flow_word_goes_to_swc() {
        let flow = "var component = 1, renders = 2, Bar = 3;\nexport default component\nFoo()\nrenders\nBar\n{}\n";
        assert_eq!(flow_finding("a.js", flow), FlowFinding::Flow);
        assert!(!ScriptText::new(flow).clears_flow());
        for code in [
            "var component = 1;\nexport default component\nFoo()\n{}\n",
            "var hook = 1;\nexport default hook\nuseFoo()\n{}\n",
            "var type = 1, T;\nexport default type\nT = 1;\n",
            "var declare = 1;\nexport default declare\nvar x = 2;\n",
            "var opaque = 1;\nexport default opaque\n",
        ] {
            assert_eq!(flow_finding("a.js", code), FlowFinding::None, "{code}");
            assert!(!ScriptText::new(code).clears_flow(), "{code}");
        }
        for code in [
            "var component = 1, renders = 2, Bar = 3;\nx: component\nFoo()\nrenders\nBar\n{}\n",
            "var component = 1, renders = 2, Bar = 3;\n{ component\nFoo()\nrenders\nBar\n{} }\n",
            "var component = 1, renders = 2, Bar = 3, y = 1;\nif (y) component\nFoo()\nrenders\nBar\n{}\n",
        ] {
            assert!(!ScriptText::new(code).clears_flow(), "{code}");
        }
        for code in ["var component = 1;\nconst q = component\nFoo()\n{}\n", "var component = 1;\nf(component\n)\n"] {
            assert_eq!(flow_finding("a.js", code), FlowFinding::None, "{code}");
            assert!(ScriptText::new(code).clears_flow(), "{code}");
        }
    }

    /// The class-field rule finds what SWC's predicate finds: a field with no value in a class declaration or
    /// expression, static, with a computed key, in a nested class; not a private field, a field with a value, an
    /// accessor or a method.
    #[test]
    fn the_fields_are_found_as_swc_finds_them() {
        for (code, removed) in [
            ("class A extends B { x; }\n", true),
            ("class A { static y; }\n", true),
            ("const k = 'a';\nclass A { [k]; }\n", true),
            ("const B = class { x; };\n", true),
            ("class A { m() { class D { z; } } }\n", true),
            ("class A { 'q'; 1; }\n", true),
            ("class A { #x; }\n", false),
            ("class A { x = undefined; }\n", false),
            ("class A { static y = 1; #z = 2; }\n", false),
            ("class A { m() {} get g() { return 1 } }\n", false),
            ("export const a = 1;\n", false),
        ] {
            let script = ScriptText::new(code);
            assert!(script.clears_flow(), "{code}");
            assert_eq!(!script.clears_fields(), removed, "{code}");
            assert_eq!(has_untyped_field("a.js", code), removed, "{code}");
        }
    }

    /// The `as` gap in other shapes: SWC's Flow parse reads `a<b, c> as d` and `a<b<c>> as d` (a sequence and `>>`
    /// to Oxc) as a cast of an instantiation, so it finds Flow; the pre-check does not clear a script that names `as`
    /// or `satisfies`.
    #[test]
    fn a_script_that_names_as_or_satisfies_goes_to_swc() {
        for code in [
            "var a = 1, b = 2, c = 3, as = 4, d = 5, x;\nx = a < b, c > as\nd;\n",
            "var a = 1, b = 2, c = 3, as = 4, d = 5, x;\nx = a < b < c >> as\nd;\n",
            "var a = 1, b = 2, satisfies = 4, d = 5, x;\nx = a < b > satisfies\nd;\n",
        ] {
            assert_ne!(flow_finding("a.js", code), FlowFinding::None, "{code}");
            assert!(!ScriptText::new(code).clears_flow(), "{code}");
        }
        // A plain use of the name: no Flow to SWC; the pre-check leaves it to SWC all the same.
        let code = "var as = 3;\nmodule.exports = as;\n";
        assert_eq!(flow_finding("a.js", code), FlowFinding::None);
        assert!(!ScriptText::new(code).clears_flow());
    }

    /// With no pre-check, each question goes to SWC.
    #[test]
    fn a_script_without_the_precheck_clears_nothing() {
        let script = ScriptText::without_precheck("export const a = 1;\n");
        assert!(!script.clears_flow());
        assert!(!script.clears_fields());
    }
}
