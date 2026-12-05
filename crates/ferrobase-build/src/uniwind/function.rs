//! The `Function` constructor of uniwind's build code. The sandbox has no run-time compilation (`crate::quickjs`), but
//! uniwind's native style compiler uses `new Function(body)` in three places: two check that a value is valid
//! JavaScript (`css-processor/utils.ts` 50-58, `serialize.ts` 104-113; the function is never called), and one computes
//! a `calc()` of numbers (`functions.ts` 218-228; `new Function('return 2 * 8 + \'px\'')()`). Without a working
//! constructor every check fails and uniwind skips every style.
//!
//! Here a body is first parsed on its own as a function body with SWC, as `new Function` parses it apart from its
//! wrapper: an invalid body is a `SyntaxError`, and a body cannot close the wrapper and run code outside it. Only a
//! call runs the body: in a second sandbox of the run, which has the same limits, no clock, no random source and no
//! host function, and which nothing of the build reads. The call gives back a JSON value. A time limit or the memory
//! limit of that sandbox is a build error, not an error that uniwind's code could catch.
use std::cell::RefCell;

use swc_common::{FileName, GLOBALS, Globals, SourceMap, sync::Lrc};
use swc_ecma_ast::EsVersion;
use swc_ecma_parser::{EsSyntax, Syntax, parse_file_as_script};

use super::SCRIPT_LIMIT;
use crate::quickjs::{Sandbox, ScriptError};

/// Script of the run's prelude: `__uniwindFunction`, the `Function` that the bundle of uniwind's build code sees
/// (`UniwindRun::start` binds it). Only a body is supported: uniwind gives no parameters.
pub(super) const PRELUDE: &str = r"
(() => {
    const make = (args) => {
        if (args.length > 1) {
            throw new Error('uniwind\'s build code made a Function with parameters; the build supports only a body')
        }
        const body = args.length === 0 ? '' : String(args[0])
        const checked = JSON.parse(__function(body, false))
        if ('error' in checked) throw new SyntaxError(checked.error)
        return function anonymous() {
            const result = JSON.parse(__function(body, true))
            if ('error' in result) throw new Error(result.error)
            return 'json' in result ? JSON.parse(result.json) : undefined
        }
    }
    globalThis.__uniwindFunction = new Proxy(Function, {
        construct: (_, args) => make(args),
        apply: (_, __, args) => make(args),
    })
})()
";

/// The sandbox in which bodies run, made at the first call.
#[derive(Default)]
pub(super) struct Functions(RefCell<Option<Sandbox>>);

/// What `__function` gives back to uniwind's code.
enum Reply {
    /// The body is valid; after a run, its result as JSON (`None` for `undefined` and other values without JSON).
    Ok(Option<String>),
    /// The body threw, or is not valid (`SyntaxError`); the text.
    Thrown(String),
}

impl Functions {
    /// `__function(body, run)`: the JSON text of `{}`, `{"json": "<result>"}` or `{"error": "<text>"}`. A failure of
    /// the sandbox itself (time, memory, the engine) is `Err`, for the run's `failure`.
    pub(super) fn call(&self, body: &str, run: bool) -> Result<String, String> {
        let reply = match check_body(body) {
            Err(error) => Reply::Thrown(error),
            Ok(()) if run => self.run(body)?,
            Ok(()) => Reply::Ok(None),
        };
        let json = match reply {
            Reply::Ok(None) => serde_json::json!({}),
            Reply::Ok(Some(json)) => serde_json::json!({ "json": json }),
            Reply::Thrown(error) => serde_json::json!({ "error": error }),
        };
        Ok(json.to_string())
    }

    fn run(&self, body: &str) -> Result<Reply, String> {
        let mut sandbox = self.0.borrow_mut();
        if sandbox.is_none() {
            *sandbox = Some(Sandbox::new(SCRIPT_LIMIT).map_err(|e| format!("cannot start the sandbox of uniwind's Function: {e}"))?);
        }
        let Some(sandbox) = sandbox.as_ref() else { unreachable!("the sandbox was made above") };
        // The body was parsed on its own as a function body, so the wrapper holds all of it.
        let script = format!("JSON.stringify((function anonymous(\n) {{\n{body}\n}})())");
        match sandbox.with(|ctx| ctx.eval::<Option<String>, _>(script)) {
            Ok(json) => Ok(Reply::Ok(json)),
            Err(ScriptError::Thrown(text)) => Ok(Reply::Thrown(text)),
            Err(error) => Err(format!("a Function of uniwind's build code failed: {error}")),
        }
    }
}

/// Parses `body` on its own as the body of a (sloppy) function, as `new Function` does. The text of the error.
fn check_body(body: &str) -> Result<(), String> {
    GLOBALS.set(&Globals::new(), || {
        let cm: Lrc<SourceMap> = Lrc::default();
        let file = cm.new_source_file(FileName::Anon.into(), body.to_string());
        let syntax = Syntax::Es(EsSyntax { allow_return_outside_function: true, ..EsSyntax::default() });
        let mut recovered = Vec::new();
        let parsed = parse_file_as_script(&file, syntax, EsVersion::latest(), None, &mut recovered);
        match (parsed, recovered.first()) {
            (Err(error), _) => Err(error.kind().msg().into_owned()),
            (Ok(_), Some(error)) => Err(error.kind().msg().into_owned()),
            (Ok(_), None) => Ok(()),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(body: &str, run: bool) -> serde_json::Value {
        serde_json::from_str(&Functions::default().call(body, run).unwrap()).unwrap()
    }

    #[test]
    fn a_valid_body_is_checked_without_running_it() {
        assert_eq!(reply("const test = function(vars) { return `absolute` }", false), serde_json::json!({}));
        // Not run: a check of a body that would loop for ever ends.
        assert_eq!(reply("for (;;) {}", false), serde_json::json!({}));
    }

    #[test]
    fn an_invalid_body_is_a_syntax_error() {
        for body in ["const test = ", "function validateJS() { const obj = ({ a: }) }", "}); (function () {", "/* open"] {
            assert!(reply(body, false).get("error").is_some(), "{body}");
        }
    }

    #[test]
    fn a_call_runs_the_body_and_gives_its_json_value() {
        assert_eq!(reply("return 2 * 8 + 'px'", true), serde_json::json!({ "json": "\"16px\"" }));
        assert_eq!(reply("return", true), serde_json::json!({}));
        assert!(reply("throw new Error('no')", true)["error"].as_str().unwrap().contains("no"));
        // The second sandbox has no clock either.
        assert!(reply("return Date.now()", true).get("error").is_some());
    }
}
