//! Q4: run `oxc_react_compiler` (the Rust port of React Compiler) on every source file of a large app.
use std::{
    collections::BTreeMap,
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

use oxc_allocator::Allocator;
use oxc_codegen::Codegen;
use oxc_parser::Parser;
use oxc_react_compiler::{compile, CompileResult, PluginOptions};
use oxc_semantic::SemanticBuilder;
use oxc_span::SourceType;
use rayon::prelude::*;

enum Outcome {
    /// The compiler changed the file. The value is the new code.
    Compiled(String),
    Unchanged,
    Fatal(String),
    Panic,
}

fn compile_file(path: &Path, source: &str) -> (Outcome, usize) {
    let run = std::panic::catch_unwind(|| {
        let allocator = Allocator::default();
        let source_type = SourceType::from_path(path).unwrap_or_else(|_| SourceType::tsx());
        let mut program = Parser::new(&allocator, source, source_type).parse().program;
        let result = {
            let semantic = SemanticBuilder::new().with_build_nodes(true).build(&program).semantic;
            compile(&program, &semantic, &allocator, PluginOptions::default())
        };
        match result {
            CompileResult::Success { output: Some(output), diagnostics } => {
                output.transform(&mut program);
                (Outcome::Compiled(Codegen::new().build(&program).code), diagnostics.len())
            }
            CompileResult::Success { output: None, diagnostics } => (Outcome::Unchanged, diagnostics.len()),
            CompileResult::Fatal { diagnostics } => {
                let first = diagnostics.iter().next().map(|d| format!("{d:?}")).unwrap_or_default();
                (Outcome::Fatal(first.chars().take(200).collect()), diagnostics.len())
            }
        }
    });
    run.unwrap_or((Outcome::Panic, 0))
}

/// React Compiler for one app source file. `None` when the compiler made no change.
pub fn compile_source(path: &Path, source: &str) -> anyhow::Result<Option<String>> {
    match compile_file(path, source).0 {
        Outcome::Compiled(code) => Ok(Some(code)),
        Outcome::Unchanged => Ok(None),
        Outcome::Fatal(message) => anyhow::bail!("React Compiler: {}: {message}", path.display()),
        Outcome::Panic => anyhow::bail!("React Compiler stopped on {}", path.display()),
    }
}

fn source_files(root: &Path) -> Vec<PathBuf> {
    let skip_dirs = ["node_modules", "dist", "build", "ios", "android", "generated", "tests", "e2e", "__tests__", "pb_data", "Pods"];
    walkdir::WalkDir::new(root)
        .into_iter()
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            !(name.starts_with('.') && e.depth() > 0) && !skip_dirs.contains(&name.as_ref())
        })
        .filter_map(Result::ok)
        .map(|e| e.into_path())
        .filter(|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let is_source = name.ends_with(".tsx") || name.ends_with(".ts");
            let is_other = name.ends_with(".d.ts") || name.contains(".test.") || name.contains(".spec.");
            p.is_file() && is_source && !is_other
        })
        .collect()
}

/// The sizes of the memo caches in compiled code: each `_c(<n>)` call.
fn memo_slots(code: &str) -> Vec<u32> {
    code.split("_c(").skip(1).filter_map(|rest| rest.split(')').next()?.parse().ok()).collect()
}

pub fn run(root: &Path, cache: &Path, report: Option<&Path>) -> anyhow::Result<()> {
    std::fs::create_dir_all(cache)?;
    // a panic in the compiler is counted, not printed
    std::panic::set_hook(Box::new(|_| {}));
    let files = source_files(root);
    let started = std::time::Instant::now();
    let cache_hits = AtomicUsize::new(0);
    let results: Vec<(PathBuf, String, usize)> = files
        .par_iter()
        .filter_map(|path| {
            let source = std::fs::read_to_string(path).ok()?;
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            (&source, "oxc_react_compiler 0.143.0").hash(&mut hasher);
            let cached = cache.join(format!("{:016x}", hasher.finish()));
            if let Ok(entry) = std::fs::read_to_string(&cached) {
                cache_hits.fetch_add(1, Ordering::Relaxed);
                let (kind, code) = entry.split_once('\n').unwrap_or((&entry, ""));
                return Some((path.clone(), format!("{kind}\n{code}"), 0));
            }
            let (outcome, diagnostics) = compile_file(path, &source);
            let entry = match outcome {
                Outcome::Compiled(code) => format!("compiled\n{code}"),
                Outcome::Unchanged => "unchanged\n".to_string(),
                Outcome::Fatal(message) => format!("fatal\n{message}"),
                Outcome::Panic => "panic\n".to_string(),
            };
            let _ = std::fs::write(&cached, &entry);
            Some((path.clone(), entry, diagnostics))
        })
        .collect();
    let wall_ms = started.elapsed().as_millis();
    let count = |kind: &str| results.iter().filter(|(_, entry, _)| entry.starts_with(kind)).count();
    let mut compiled_files = BTreeMap::new();
    for (path, entry, _) in &results {
        if let Some(code) = entry.strip_prefix("compiled\n") {
            compiled_files.insert(path.display().to_string(), memo_slots(code));
        }
    }
    let unchanged_files: Vec<String> = results
        .iter()
        .filter(|(path, entry, _)| entry.starts_with("unchanged") && path.extension().is_some_and(|e| e == "tsx"))
        .map(|(path, _, _)| path.display().to_string())
        .collect();
    let problems: Vec<String> = results
        .iter()
        .filter(|(_, entry, _)| entry.starts_with("fatal") || entry.starts_with("panic"))
        .map(|(path, entry, _)| format!("{}: {}", path.display(), entry.replace('\n', " ")))
        .collect();
    let summary = serde_json::json!({
        "files": results.len(),
        "compiled": count("compiled"),
        "unchanged": count("unchanged"),
        "fatal": count("fatal"),
        "panics": count("panic"),
        "diagnostics": results.iter().map(|(_, _, d)| d).sum::<usize>(),
        "wallMs": wall_ms,
        "cacheHits": cache_hits.load(Ordering::Relaxed),
        "threads": rayon::current_num_threads(),
    });
    println!("{summary}");
    if let Some(report) = report {
        std::fs::write(
            report,
            serde_json::to_string_pretty(
                &serde_json::json!({ "summary": summary, "compiled": compiled_files, "unchangedTsx": unchanged_files, "problems": problems }),
            )?,
        )?;
    }
    Ok(())
}
