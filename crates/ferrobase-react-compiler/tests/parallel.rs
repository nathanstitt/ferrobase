//! The port has process-wide counters (`NEXT_VALUE_ID`, `REF_ID_COUNTER`, the shape `COUNTER`): a file compiled
//! on several threads at once must give the bytes and the diagnostics that it gives alone.
use std::{path::Path, sync::Barrier, thread};

use ferrobase_react_compiler::{Input, Options, Outcome, Outlining, compile};

const OPTIONS: Options = Options { jsx_in_js: true, outlining: Outlining::On };
const THREADS: usize = 8;
const ROUNDS: usize = 6;

/// The corpus of the reference test, and inputs with skipped functions and notes.
fn files() -> Vec<(String, String)> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/corpus");
    let mut files: Vec<(String, String)> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|entry| {
            let path = entry.unwrap_or_else(|e| panic!("{e}")).path();
            let name = format!("app/{}", path.file_name().unwrap_or_default().to_string_lossy());
            (name, std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display())))
        })
        .collect();
    files.sort();
    files.push((
        "app/bad.tsx".to_string(),
        "import { useRef, useMemo } from 'react'\nexport function Bad({ x }) {\n    const r = useRef(0)\n    r.current += 1\n    return <p>{r.current}</p>\n}\nexport function Note({ x }) {\n    useMemo(() => f(x), [x])\n    return <p>{x}</p>\n}\n".to_string(),
    ));
    files
}

#[test]
fn files_compiled_on_parallel_threads_give_their_single_thread_result() {
    let files = files();
    assert!(files.len() > 10, "the corpus is missing: {}", files.len());
    let alone: Vec<Outcome> = files.iter().map(|(name, source)| compile(&Input { name, source, map: true, options: OPTIONS })).collect();
    assert!(alone.iter().any(|o| matches!(o, Outcome::Compiled { .. })), "the compiler compiled no file");
    assert!(alone.iter().any(|o| matches!(o, Outcome::Compiled { skipped, notes, .. } | Outcome::Unchanged { skipped, notes, .. } if !skipped.is_empty() || !notes.is_empty())), "no file has diagnostics");

    // All threads start together, and each takes the files in another order, so the compiles interleave.
    let barrier = Barrier::new(THREADS);
    let differences: Vec<String> = thread::scope(|scope| {
        let handles: Vec<_> = (0..THREADS)
            .map(|thread| {
                let (files, alone, barrier) = (&files, &alone, &barrier);
                ferrobase_spawn::spawn_scoped(scope, move || {
                    barrier.wait();
                    let mut differences = Vec::new();
                    for round in 0..ROUNDS {
                        for k in 0..files.len() {
                            let index = (k + thread * 3 + round) % files.len();
                            let (name, source) = &files[index];
                            if compile(&Input { name, source, map: true, options: OPTIONS }) != alone[index] {
                                differences.push(format!("{name} (thread {thread}, round {round})"));
                            }
                        }
                    }
                    differences
                })
            })
            .collect();
        handles.into_iter().flat_map(|handle| handle.join().unwrap_or_else(|_| panic!("a thread panicked"))).collect()
    });
    assert_eq!(differences, Vec::<String>::new());
}
