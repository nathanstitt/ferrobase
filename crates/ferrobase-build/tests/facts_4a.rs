//! Facts about Rolldown that part 4a-2 depends on (`docs/plans/2026-12-14-packages-4a-facts.md`, fact B7): several
//! inputs with code splitting on, the names of the output files, the import that an entry writes for a shared chunk, and
//! what a literal `import()` gives. An upgrade of Rolldown that changes one of them fails here.
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use rolldown::{Bundler, BundlerOptions, InputItem, OutputFormat, Platform, RawMinifyOptions, SourceMapType};
use rolldown_common::Output;

/// What a build made: the file name, the code and whether a map came with it, of each chunk.
struct Made {
    files: Vec<(String, String, bool)>,
}

impl Made {
    fn code(&self, file: &str) -> &str {
        match self.files.iter().find(|(name, _, _)| name == file) {
            Some((_, code, _)) => code,
            None => panic!("no output file {file}; the files are {:?}", self.names()),
        }
    }

    fn names(&self) -> Vec<&str> {
        self.files.iter().map(|(name, _, _)| name.as_str()).collect()
    }

    /// The names of the files that are no entry.
    fn chunks<'a>(&'a self, entries: &[&str]) -> Vec<&'a str> {
        self.names().into_iter().filter(|name| !entries.contains(name)).collect()
    }
}

fn write(dir: &Path, relative: &str, text: &str) {
    let file = dir.join(relative);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

/// Builds the entries `names` (each `<name>/index.ts` of `dir`) in one build with code splitting, as the server build
/// does: `[name].js` for an entry, `chunk-[hash].js` for a chunk, and the instance of each entry as an external module.
async fn build(dir: &Path, names: &[&str]) -> Made {
    let dir: PathBuf = dir.canonicalize().unwrap();
    let options = BundlerOptions {
        input: Some(names.iter().map(|name| InputItem { name: Some((*name).into()), import: format!("./{name}/index.ts") }).collect()),
        cwd: Some(dir.clone()),
        dir: Some(dir.join(".out").display().to_string()),
        platform: Some(Platform::Neutral),
        format: Some(OutputFormat::Esm),
        code_splitting: Some(rolldown::CodeSplittingMode::Bool(true)),
        entry_filenames: Some("[name].js".to_string().into()),
        chunk_filenames: Some("chunk-[hash].js".to_string().into()),
        minify: Some(RawMinifyOptions::Bool(false)),
        sourcemap: Some(SourceMapType::Hidden),
        external: Some(names.iter().map(|name| format!("ferrobase:server/{name}")).collect::<Vec<_>>().into()),
        ..Default::default()
    };
    let mut bundler = Bundler::new(options).unwrap();
    let output = match bundler.generate().await {
        Ok(output) => output,
        Err(errors) => panic!("the build failed: {:?}", errors.into_vec().iter().map(ToString::to_string).collect::<Vec<_>>()),
    };
    let mut files: Vec<(String, String, bool)> = output
        .assets
        .iter()
        .filter_map(|asset| match asset {
            Output::Chunk(chunk) => Some((chunk.filename.to_string(), chunk.code.clone(), chunk.map.is_some())),
            Output::Asset(_) => None,
        })
        .collect();
    files.sort();
    Made { files }
}

const SHARED: &str = "export const pad = (text: string): string => `${text}-padded-by-the-shared-module`\n";

fn two_entries(dir: &Path) {
    write(dir, "shared.ts", SHARED);
    write(dir, "a/index.ts", "import { db } from 'ferrobase:server/a'\nimport { pad } from '../shared.ts'\ndb(pad('a'))\n");
    write(dir, "b/index.ts", "import { db } from 'ferrobase:server/b'\nimport { pad } from '../shared.ts'\ndb(pad('b'))\n");
}

/// B7, names: two entries that share a module give `a.js`, `b.js` and one `chunk-<hash>.js`, each with a map.
#[tokio::test]
async fn two_entries_that_share_a_module_give_two_entry_files_and_one_chunk() {
    let dir = ferrobase_testlog::private_tempdir();
    two_entries(dir.path());
    let made = build(dir.path(), &["a", "b"]).await;
    let names: BTreeSet<&str> = made.names().into_iter().collect();
    let chunks = made.chunks(&["a.js", "b.js"]);
    assert_eq!(chunks.len(), 1, "one shared chunk: {names:?}");
    let chunk = chunks[0];
    assert!(
        chunk
            .strip_prefix("chunk-")
            .and_then(|rest| rest.strip_suffix(".js"))
            .is_some_and(|hash| !hash.is_empty() && hash.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')),
        "the chunk file {chunk} is chunk-<hash>.js with a hash of [A-Za-z0-9_-]"
    );
    assert!(names.contains("a.js") && names.contains("b.js"), "{names:?}");
    assert_eq!(names.len(), 3, "no other file: {names:?}");
    assert!(made.files.iter().all(|(_, _, mapped)| *mapped), "each file has a source map");
    assert!(made.code(chunk).contains("padded-by-the-shared-module"), "the shared module is in the chunk");
    assert!(!made.code("a.js").contains("padded-by-the-shared-module"), "and not in an entry");
}

/// B7, the import text: an entry imports the instance by its name as written and the chunk as `./<chunk file>`; the
/// chunk imports nothing.
#[tokio::test]
async fn an_entry_imports_its_instance_by_name_and_the_chunk_by_a_relative_path() {
    let dir = ferrobase_testlog::private_tempdir();
    two_entries(dir.path());
    let made = build(dir.path(), &["a", "b"]).await;
    let chunks = made.chunks(&["a.js", "b.js"]);
    let chunk = chunks[0];
    for (entry, instance) in [("a.js", "ferrobase:server/a"), ("b.js", "ferrobase:server/b")] {
        let code = made.code(entry);
        assert!(code.contains(&format!("from \"{instance}\"")), "{entry} imports {instance}:\n{code}");
        assert!(code.contains(&format!("from \"./{chunk}\"")), "{entry} imports ./{chunk}:\n{code}");
        let other = if entry == "a.js" { "ferrobase:server/b" } else { "ferrobase:server/a" };
        assert!(!code.contains(other), "{entry} does not name the instance of the other entry");
    }
    assert!(!made.code(chunk).contains("import "), "the chunk imports nothing:\n{}", made.code(chunk));
}

/// B7, a literal `import()` of a package file: Rolldown makes a chunk of its own for the file and the call stays as
/// `import("./chunk-<hash>.js")` in the importing entry.
#[tokio::test]
async fn a_literal_dynamic_import_gives_a_chunk_of_its_own_and_stays_a_call() {
    let dir = ferrobase_testlog::private_tempdir();
    write(dir.path(), "late.ts", "export const late = (): string => 'the-late-module'\n");
    write(
        dir.path(),
        "c/index.ts",
        "import { db } from 'ferrobase:server/c'\nconst load = async () => (await import('../late.ts')).late()\ndb(load)\n",
    );
    let made = build(dir.path(), &["c"]).await;
    let chunks = made.chunks(&["c.js"]);
    assert_eq!(chunks.len(), 1, "the dynamic import has one chunk: {:?}", made.names());
    let chunk = chunks[0];
    assert!(made.code(chunk).contains("the-late-module"), "the file is in the chunk");
    assert!(!made.code("c.js").contains("the-late-module"), "and not in the entry");
    assert!(made.code("c.js").contains(&format!("import(\"./{chunk}\")")), "the entry keeps the call:\n{}", made.code("c.js"));
}
