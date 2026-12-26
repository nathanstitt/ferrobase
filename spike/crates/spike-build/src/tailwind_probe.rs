//! Q5 probe: run Tailwind's compiler (the `tailwindcss` npm package, plain JS) in QuickJS, with no Node.
use std::path::Path;

const DRIVER: &str = r#"
globalThis.console = { log() {}, warn() {}, error(...a) { globalThis.__errors.push(a.join(' ')) }, info() {}, debug() {} };
globalThis.__errors = [];
if (typeof structuredClone === 'undefined') globalThis.structuredClone = (v) => JSON.parse(JSON.stringify(v));
const module = { exports: {} };
(function (module, exports, require) { __TAILWIND__ })(module, module.exports, (id) => { throw new Error('require: ' + id) });
const tailwind = module.exports;
(async () => {
    const compiler = await tailwind.compile(__CSS__, {
        base: __BASE__,
        loadStylesheet: async (id, base) => {
            const path = __resolveStylesheet(id, base);
            return { path, base: path.slice(0, path.lastIndexOf('/')), content: __readFile(path) };
        },
        loadModule: async (id) => { throw new Error('loadModule is not supported in the probe: ' + id) },
    });
    return compiler.build(__CANDIDATES__);
})()
"#;

pub fn run(css_file: &Path, package: &Path, candidates: &[String]) -> anyhow::Result<String> {
    let tailwind = std::fs::read_to_string(package.join("dist/lib.js"))?;
    let css = std::fs::read_to_string(css_file)?;
    let base = css_file.parent().unwrap().display().to_string();
    let script = DRIVER
        .replace("__TAILWIND__", &tailwind)
        .replace("__CSS__", &format!("{css:?}"))
        .replace("__BASE__", &format!("{base:?}"))
        .replace("__CANDIDATES__", &format!("{candidates:?}"));
    let package = package.to_path_buf();
    let runtime = rquickjs::Runtime::new()?;
    let context = rquickjs::Context::full(&runtime)?;
    context.with(|ctx| -> anyhow::Result<String> {
        let globals = ctx.globals();
        globals
            .set("__readFile", rquickjs::Function::new(ctx.clone(), |path: String| std::fs::read_to_string(path).unwrap_or_default())?)?;
        // `tailwindcss` → the package's index.css; a relative id → relative to the importing file
        globals.set(
            "__resolveStylesheet",
            rquickjs::Function::new(ctx.clone(), move |id: String, base: String| {
                if id == "tailwindcss" {
                    package.join("index.css").display().to_string()
                } else if id == "uniwind" {
                    package.join("../uniwind/uniwind.css").display().to_string()
                } else if let Some(rest) = id.strip_prefix("tailwindcss/") {
                    package.join(rest).display().to_string()
                } else {
                    Path::new(&base).join(&id).display().to_string()
                }
            })?,
        )?;
        // the script's value is a promise; `finish` runs QuickJS jobs until it settles
        let promise: rquickjs::Promise = ctx.eval(script).map_err(|e| anyhow::anyhow!("eval failed: {e:?}: {:?}", ctx.catch()))?;
        promise.finish::<String>().map_err(|e| anyhow::anyhow!("Tailwind failed in QuickJS: {e:?}: {:?}", ctx.catch()))
    })
}
