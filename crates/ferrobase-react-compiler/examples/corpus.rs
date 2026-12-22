//! Runs React Compiler on every TypeScript file of a large app, for the local check of each upgrade of the compiler
//! (the README, "What CI proves"):
//!
//! ```text
//! cargo run --release -p ferrobase-react-compiler --example corpus -- <dir> [--report <file>]
//! ```
//!
//! It compiles each `.ts` and `.tsx` file under `<dir>`, with the options of the web build. Stdout is one JSON line.
//! The report file is the input of `tools/react-compiler-corpus-compare.mjs`. The exit code is 1 when the compiler
//! panicked on a file or when the tree has no file; a file that the parser rejects is counted and is no exit 1.

use std::{
    collections::BTreeMap,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    time::Instant,
};

use ferrobase_react_compiler::{Input, Options, Outcome, Outlining, PANIC_REASON, compile};

/// The directories that the walk does not enter, as the spike's benchmark (`compiler_bench.rs`): dependencies,
/// outputs, native projects, generated code, tests and the data of a server. A directory whose name starts with a
/// dot is not entered either.
const SKIPPED_DIRS: &[&str] =
    &["node_modules", "dist", "build", "ios", "android", "generated", "tests", "e2e", "__tests__", "pb_data", "Pods"];

/// The options of the web build and of the Babel plugin's default, so that the Babel comparison compares the same
/// options.
const OPTIONS: Options = Options { jsx_in_js: false, outlining: Outlining::On };

/// The stack of a compile thread, as the build's (`COMPILE_STACK` of `ferrobase-build`).
const STACK: usize = 64 * 1024 * 1024;

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut stdout = std::io::stdout();
    std::process::ExitCode::from(run(&args, &mut stdout))
}

/// Whether the walk takes the file `path`: `.ts` or `.tsx`, not `.d.ts`, not a test (`*.test.*`, `*.spec.*`).
fn wanted(path: &Path) -> bool {
    let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
    let script = name.ends_with(".ts") || name.ends_with(".tsx");
    script && !name.ends_with(".d.ts") && !name.contains(".test.") && !name.contains(".spec.")
}

/// The files of the tree `root` that the run compiles, sorted. A link is not followed.
fn files(root: &Path) -> Result<Vec<PathBuf>, String> {
    let entered = |entry: &walkdir::DirEntry| {
        let name = entry.file_name().to_string_lossy();
        entry.depth() == 0 || !entry.file_type().is_dir() || !(name.starts_with('.') || SKIPPED_DIRS.contains(&name.as_ref()))
    };
    let mut found = Vec::new();
    for entry in walkdir::WalkDir::new(root).into_iter().filter_entry(entered) {
        let entry = entry.map_err(|error| format!("cannot read {}: {error}", root.display()))?;
        if entry.file_type().is_file() && wanted(entry.path()) {
            found.push(entry.into_path());
        }
    }
    found.sort();
    Ok(found)
}

/// The size of each memo cache in compiled code: the number of each call `_c<digits>(<n>)` that no name character
/// comes before (the local name of the cache function is `_c`, or `_c2` and so on when the file has a `_c`).
fn cache_sizes(code: &str) -> Vec<u32> {
    let is_name = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    let mut sizes = Vec::new();
    for (at, _) in code.match_indices("_c") {
        if code[..at].chars().next_back().is_some_and(is_name) {
            continue;
        }
        let rest = code[at + 2..].trim_start_matches(|c: char| c.is_ascii_digit());
        let Some(inner) = rest.strip_prefix('(') else { continue };
        let digits: String = inner.chars().take_while(char::is_ascii_digit).collect();
        if !digits.is_empty()
            && inner[digits.len()..].starts_with(')')
            && let Ok(size) = digits.parse()
        {
            sizes.push(size);
        }
    }
    sizes
}

/// What the compiler did with one file.
enum FileOutcome {
    Compiled { caches: Vec<u32>, skipped: Vec<String> },
    Unchanged { skipped: Vec<String> },
    AlreadyCompiled,
    Failed { reason: String },
}

/// Compiles each file on one thread for each CPU, and gives the results in the order of `files`.
fn compile_all(root: &Path, files: &[PathBuf]) -> Vec<(String, FileOutcome)> {
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<Option<(String, FileOutcome)>>> = Mutex::new((0..files.len()).map(|_| None).collect());
    let threads = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
    std::thread::scope(|scope| {
        for _ in 0..threads {
            let worker = ferrobase_spawn::thread("corpus").stack_size(STACK).spawn_scoped(scope, || {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(path) = files.get(index) else { break };
                    let name = path.strip_prefix(root).unwrap_or(path).to_string_lossy().replace('\\', "/");
                    let result = match std::fs::read_to_string(path) {
                        Ok(source) => compile_one(&name, &source),
                        Err(error) => FileOutcome::Failed { reason: format!("cannot read: {error}") },
                    };
                    results.lock().unwrap_or_else(PoisonError::into_inner)[index] = Some((name, result));
                }
            });
            if let Err(error) = worker {
                eprintln!("cannot start a compile thread: {error}");
            }
        }
    });
    results.into_inner().unwrap_or_else(PoisonError::into_inner).into_iter().flatten().collect()
}

fn compile_one(name: &str, source: &str) -> FileOutcome {
    let reasons = |skipped: Vec<ferrobase_react_compiler::Skipped>| -> Vec<String> {
        skipped.into_iter().map(|s| s.diagnostics.first().map(|d| d.reason.clone()).unwrap_or_default()).collect()
    };
    match compile(&Input { name, source, map: false, options: OPTIONS }) {
        Outcome::Compiled { code, skipped, .. } => FileOutcome::Compiled { caches: cache_sizes(&code), skipped: reasons(skipped) },
        Outcome::Unchanged { skipped, .. } => FileOutcome::Unchanged { skipped: reasons(skipped) },
        Outcome::AlreadyCompiled => FileOutcome::AlreadyCompiled,
        Outcome::Failed { reason } => FileOutcome::Failed { reason },
    }
}

/// The run of `corpus <dir> [--report <file>]`: writes the JSON line to `out`, and gives the exit code.
fn run(args: &[String], out: &mut impl Write) -> u8 {
    let (dir, report) = match args {
        [dir] => (Path::new(dir), None),
        [dir, flag, file] if flag == "--report" => (Path::new(dir), Some(Path::new(file))),
        _ => {
            eprintln!("usage: corpus <dir> [--report <file>]");
            return 2;
        }
    };
    let files = match files(dir) {
        Ok(files) => files,
        Err(error) => {
            eprintln!("{error}");
            return 1;
        }
    };
    if files.is_empty() {
        eprintln!("{}: no .ts or .tsx file to compile", dir.display());
        return 1;
    }
    let started = Instant::now();
    let results = compile_all(dir, &files);
    let wall_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    let (mut compiled, mut unchanged_tsx, mut failed) = (Vec::new(), Vec::new(), Vec::new());
    let (mut unchanged, mut already, mut panics, mut skipped_functions) = (0_u64, 0_u64, 0_u64, 0_u64);
    let mut by_reason: BTreeMap<String, u64> = BTreeMap::new();
    for (file, result) in results {
        let skipped = match result {
            FileOutcome::Compiled { caches, skipped } => {
                compiled.push(serde_json::json!({ "file": file, "caches": caches }));
                skipped
            }
            FileOutcome::Unchanged { skipped } => {
                unchanged += 1;
                if file.ends_with(".tsx") {
                    unchanged_tsx.push(serde_json::Value::from(file));
                }
                skipped
            }
            FileOutcome::AlreadyCompiled => {
                already += 1;
                Vec::new()
            }
            FileOutcome::Failed { reason } => {
                panics += u64::from(reason.starts_with(PANIC_REASON));
                failed.push(serde_json::json!({ "file": file, "reason": reason }));
                Vec::new()
            }
        };
        for reason in skipped {
            skipped_functions += 1;
            *by_reason.entry(reason).or_default() += 1;
        }
    }
    let line = serde_json::json!({
        "files": files.len(),
        "compiled": compiled.len(),
        "unchanged": unchanged,
        "alreadyCompiled": already,
        "failed": failed.len(),
        "panics": panics,
        "skippedFunctions": skipped_functions,
        "wallMs": wall_ms,
    });
    if let Some(report) = report {
        let value = serde_json::json!({
            "root": dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf()).to_string_lossy(),
            "compiled": compiled,
            "unchangedTsx": unchanged_tsx,
            "failed": failed,
            "skippedByReason": by_reason,
        });
        let written = report.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(report, format!("{value:#}\n")));
        if let Err(error) = written {
            eprintln!("cannot write {}: {error}", report.display());
            return 1;
        }
    }
    if writeln!(out, "{line}").is_err() {
        return 1;
    }
    u8::from(panics > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(root: &Path, file: &str, text: &str) {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn the_walk_skips_tests_and_dependencies() {
        let root = ferrobase_testlog::private_tempdir();
        let component = "export function A() {\n    return <p>a</p>\n}\n";
        for file in [
            "a.tsx",
            "a.test.tsx",
            "a.spec.ts",
            "types.d.ts",
            "b.js",
            "node_modules/x/b.tsx",
            ".hidden/c.tsx",
            "tests/d.tsx",
            "ios/e.ts",
            "lib/dist/f.ts",
            "pb_data/g.ts",
        ] {
            touch(root.path(), file, component);
        }
        assert_eq!(files(root.path()).unwrap(), vec![root.path().join("a.tsx")]);
    }

    #[test]
    fn a_tree_with_no_file_is_an_error() {
        let root = ferrobase_testlog::private_tempdir();
        touch(root.path(), "node_modules/x/b.tsx", "export const b = 1\n");
        let mut out = Vec::new();
        assert_eq!(run(&[root.path().to_string_lossy().into_owned()], &mut out), 1);
        assert!(out.is_empty());
    }

    #[test]
    fn a_run_counts_each_outcome_and_writes_the_report() {
        let root = ferrobase_testlog::private_tempdir();
        touch(root.path(), "app/a.tsx", "export function A({ x }) {\n    const y = [x]\n    return <p>{y}</p>\n}\n");
        touch(root.path(), "app/b.tsx", "export const b = 1\n");
        touch(root.path(), "app/c.ts", "export const = ;\n");
        let report = root.path().join("out/report.json");
        let args = [root.path().to_string_lossy().into_owned(), "--report".into(), report.to_string_lossy().into_owned()];
        let mut out = Vec::new();
        assert_eq!(run(&args, &mut out), 0);
        let line: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!((line["files"].as_u64(), line["compiled"].as_u64()), (Some(3), Some(1)), "{line}");
        assert_eq!((line["unchanged"].as_u64(), line["failed"].as_u64(), line["panics"].as_u64()), (Some(1), Some(1), Some(0)));
        let report: serde_json::Value = serde_json::from_slice(&std::fs::read(report).unwrap()).unwrap();
        assert_eq!(report["compiled"][0]["file"], "app/a.tsx");
        assert_eq!(report["compiled"][0]["caches"], serde_json::json!([2]), "{report}");
        assert_eq!(report["unchangedTsx"], serde_json::json!(["app/b.tsx"]));
        assert_eq!(report["failed"][0]["file"], "app/c.ts");
    }

    #[test]
    fn the_cache_sizes_are_read_from_each_call_of_the_cache_function() {
        let code = "import { c as _c } from 'react/compiler-runtime'\nconst $ = _c(3)\nconst t = my_c(9)\nconst $2 = _c2(12)\n";
        assert_eq!(cache_sizes(code), vec![3, 12]);
    }
}
