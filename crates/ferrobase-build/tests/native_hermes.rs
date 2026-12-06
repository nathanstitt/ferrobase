//! The Hermes step of the native build: `bundle.hbc` of bytecode version 99 from the compiler that
//! `tools/build-hermesc.sh` builds, with no absolute path in it, the bundle id of the plain JavaScript, and
//! a failed or wrong compiler that leaves the last output as it was.
#[path = "support/generate_app.rs"]
mod generate_app;

use std::path::{Path, PathBuf};

use ferrobase_build::{
    BYTECODE_VERSION, BuildError, Bytecode, Cancel, HERMES_COMMIT, HERMES_TAG, HermesCompiler, NativeOptions, NativeOutput, Platform,
    build_native, bytecode_version, read_native_manifest,
};
use generate_app::{KIND_ROUTES, Spec, generate_app as write_app, link_node_modules};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The compiler that `tools/build-hermesc.sh` builds.
fn hermesc() -> HermesCompiler {
    let path = repo_root().join("target/hermesc/hermesc");
    assert!(path.is_file(), "no Hermes compiler at {}; run tools/build-hermesc.sh", path.display());
    HermesCompiler { path }
}

/// A generated app with its `node_modules`, in `work/app`.
fn app(work: &Path) -> PathBuf {
    let app = work.join("app");
    write_app(&app, &Spec { routes: KIND_ROUTES, seed: 1 }).unwrap();
    link_node_modules(&app, &repo_root()).unwrap_or_else(|e| {
        panic!("cannot link node_modules ({e}); run `pnpm install --frozen-lockfile` in example/ and in crates/ferrobase-build/tests/fixture-uniwind/")
    });
    app
}

fn options(bytecode: Bytecode) -> NativeOptions {
    NativeOptions {
        platform: Platform::Ios,
        minify: true,
        bytecode,
        fingerprint: None,
        env: ferrobase_build::BuildEnv::new(),
        cancel: Cancel::new(),
        react_compiler: ferrobase_build::ReactCompiler::FromApp,
        cache: None,
        watch: ferrobase_build::CompileWatch::default(),
    }
}

async fn build(app: &Path, out: &Path, bytecode: Bytecode) -> Result<NativeOutput, BuildError> {
    build_native(app, out, &options(bytecode)).await
}

fn read_tree(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files: Vec<_> = walkdir::WalkDir::new(dir)
        .into_iter()
        .map(Result::unwrap)
        .filter(|e| e.file_type().is_file())
        .map(|e| (e.path().strip_prefix(dir).unwrap().to_string_lossy().into_owned(), std::fs::read(e.path()).unwrap()))
        .collect();
    files.sort();
    files
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

/// An executable shell script at `dir/name`.
fn script(dir: &Path, name: &str, text: &str) -> HermesCompiler {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, text).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    HermesCompiler { path }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

#[tokio::test]
async fn bundle_is_bytecode_99() {
    let work = tempfile::tempdir().unwrap();
    let app = app(work.path());
    let out = work.path().join("native");
    let output = build(&app, &out, Bytecode::Hermes(hermesc())).await.unwrap();

    assert_eq!(BYTECODE_VERSION, 99);
    assert_eq!(bytecode_version(&out.join("bundle.hbc")).unwrap(), 99);
    assert!(!out.join("bundle.js").exists(), "the plain JavaScript is not in the output");
    assert_eq!(output.manifest.launch, "bundle.hbc");
    assert_eq!(output.manifest.bytecode_version, Some(99));
    assert!(output.files.contains(&"bundle.hbc".to_string()), "{:?}", output.files);
    let manifest = read_native_manifest(&out).unwrap();
    assert_eq!(manifest, output.manifest);
    // Hermes bytecode starts with its magic number.
    let bytes = std::fs::read(out.join("bundle.hbc")).unwrap();
    assert_eq!(bytes[..8], 0x1f19_03c1_03bc_1fc6_u64.to_le_bytes());
}

#[tokio::test]
async fn bytecode_has_no_absolute_path() {
    let work = tempfile::tempdir().unwrap();
    let app = app(work.path());
    let out = work.path().join("native");
    build(&app, &out, Bytecode::Hermes(hermesc())).await.unwrap();
    let bytes = std::fs::read(out.join("bundle.hbc")).unwrap();

    let mut paths = vec![work.path().to_path_buf(), work.path().canonicalize().unwrap(), std::env::temp_dir()];
    paths.push(std::env::temp_dir().canonicalize().unwrap());
    paths.push(repo_root().canonicalize().unwrap());
    for path in paths {
        let text = path.to_string_lossy();
        assert!(!contains(&bytes, text.as_bytes()), "bundle.hbc holds the path {text}");
    }
    // The compiler gets the bare name of the plain JavaScript.
    assert!(contains(&bytes, b"bundle.js"), "bundle.hbc does not name its source as a bare file name");
}

#[tokio::test]
async fn bundle_id_is_equal_with_and_without_bytecode_inputs_changed() {
    let work = tempfile::tempdir().unwrap();
    let app = app(work.path());
    let plain = build(&app, &work.path().join("plain"), Bytecode::PlainJs).await.unwrap();
    let first = build(&app, &work.path().join("first"), Bytecode::Hermes(hermesc())).await.unwrap();
    let second = build(&app, &work.path().join("second"), Bytecode::Hermes(hermesc())).await.unwrap();

    // The tag of the launch file is an input: plain JavaScript and bytecode have different ids.
    assert_ne!(plain.manifest.bundle_id, first.manifest.bundle_id);
    // Two builds with the compiler: equal ids and equal bytes.
    assert_eq!(first.manifest.bundle_id, second.manifest.bundle_id);
    assert_eq!(read_tree(&work.path().join("first")), read_tree(&work.path().join("second")));

    // The bytecode is no input of the id: a compiler that writes other bytes of version 99 gives the same id.
    let other = script(
        work.path(),
        "other-hermesc",
        &format!(
            "#!/bin/sh\nwhile [ $# -gt 0 ]; do if [ \"$1\" = -out ]; then out=\"$2\"; fi; shift; done\n\"{}\" -emit-binary -O0 -out \"$out\" bundle.js\n",
            hermesc().path.display()
        ),
    );
    let unoptimized = build(&app, &work.path().join("unoptimized"), Bytecode::Hermes(other)).await.unwrap();
    assert!(
        std::fs::read(work.path().join("unoptimized/bundle.hbc")).unwrap() != std::fs::read(work.path().join("first/bundle.hbc")).unwrap(),
        "the compiler with -O0 wrote the same bytes, so this check proves nothing"
    );
    assert_eq!(unoptimized.manifest.bundle_id, first.manifest.bundle_id);
}

#[tokio::test]
async fn failed_compile_keeps_the_last_output() {
    let work = tempfile::tempdir().unwrap();
    let app = app(work.path());
    let parent = work.path().join("site");
    std::fs::create_dir(&parent).unwrap();
    let out = parent.join("native");
    build(&app, &out, Bytecode::Hermes(hermesc())).await.unwrap();
    let before = read_tree(&out);

    let failing = script(work.path(), "failing-hermesc", "#!/bin/sh\necho 'MARKER_COMPILER_ERROR at bundle.js:1:1' >&2\nexit 1\n");
    let error = build(&app, &out, Bytecode::Hermes(failing)).await.unwrap_err();
    assert_eq!(error.code(), "hermes", "{error}");
    let BuildError::Hermes { reason } = &error else { panic!("{error}") };
    assert!(reason.contains("MARKER_COMPILER_ERROR at bundle.js:1:1"), "the compiler's stderr is not in the reason: {reason}");
    assert_eq!(read_tree(&out), before);
    assert_eq!(names(&parent), ["native"], "a failed build left a directory beside the output");

    // A compiler path that does not exist is the same kind of error.
    let missing = HermesCompiler { path: work.path().join("no-such-hermesc") };
    let error = build(&app, &out, Bytecode::Hermes(missing)).await.unwrap_err();
    assert_eq!(error.code(), "hermes", "{error}");
    assert_eq!(read_tree(&out), before);
    assert_eq!(names(&parent), ["native"]);
}

#[tokio::test]
async fn compiler_that_writes_another_version_is_refused() {
    let work = tempfile::tempdir().unwrap();
    let app = app(work.path());
    let parent = work.path().join("site");
    std::fs::create_dir(&parent).unwrap();
    let out = parent.join("native");
    build(&app, &out, Bytecode::PlainJs).await.unwrap();
    let before = read_tree(&out);

    let mut old = 0x1f19_03c1_03bc_1fc6_u64.to_le_bytes().to_vec();
    old.extend(98_u32.to_le_bytes());
    old.extend([0_u8; 64]);
    let prepared = work.path().join("version-98.hbc");
    std::fs::write(&prepared, &old).unwrap();
    let wrong = script(
        work.path(),
        "hermesc-98",
        &format!(
            "#!/bin/sh\nwhile [ $# -gt 0 ]; do if [ \"$1\" = -out ]; then out=\"$2\"; fi; shift; done\ncp \"{}\" \"$out\"\n",
            prepared.display()
        ),
    );
    assert_eq!(bytecode_version(&prepared).unwrap(), 98);
    let error = build(&app, &out, Bytecode::Hermes(wrong)).await.unwrap_err();
    assert_eq!(error.code(), "hermes", "{error}");
    let text = error.to_string();
    assert!(text.contains("98") && text.contains("99"), "{text}");
    assert_eq!(read_tree(&out), before);
    assert_eq!(names(&parent), ["native"]);
}

#[test]
fn bytecode_version_of_a_short_file_is_an_error() {
    let work = tempfile::tempdir().unwrap();
    let file = work.path().join("short.hbc");
    std::fs::write(&file, [0_u8; 11]).unwrap();
    let error = bytecode_version(&file).unwrap_err();
    assert_eq!(error.code(), "hermes", "{error}");
    let mut bytes = vec![0_u8; 8];
    bytes.extend(0x0102_0304_u32.to_le_bytes());
    std::fs::write(&file, &bytes).unwrap();
    assert_eq!(bytecode_version(&file).unwrap(), 0x0102_0304);
}

#[test]
fn script_tag_equals_the_constant() {
    let text = std::fs::read_to_string(repo_root().join("tools/build-hermesc.sh")).unwrap();
    let value = |name: &str| {
        let prefix = format!("{name}=");
        let line = text.lines().find(|line| line.starts_with(&prefix)).unwrap_or_else(|| panic!("tools/build-hermesc.sh sets no {name}"));
        line[prefix.len()..].trim_matches('"').to_string()
    };
    assert_eq!(value("TAG"), HERMES_TAG);
    assert_eq!(value("COMMIT"), HERMES_COMMIT);
    assert_eq!(HERMES_COMMIT.len(), 40, "{HERMES_COMMIT}");
    assert_eq!(value("BYTECODE_VERSION"), BYTECODE_VERSION.to_string());
    // The last three digits of the release number are the bytecode version.
    assert!(HERMES_TAG.split('.').next().unwrap().ends_with(&format!("{BYTECODE_VERSION:03}")), "{HERMES_TAG}");
}

/// A named pipe at `path` (`mkfifo`).
fn fifo(path: &Path) {
    let status = std::process::Command::new("mkfifo").arg(path).status().unwrap();
    assert!(status.success(), "mkfifo {} failed", path.display());
}

/// Whether a process with this pid exists (`kill -0`).
fn process_exists(pid: &str) -> bool {
    std::process::Command::new("kill").args(["-0", pid]).stderr(std::process::Stdio::null()).status().unwrap().success()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_during_compile_kills_the_compiler_and_keeps_the_last_output() {
    let work = tempfile::tempdir().unwrap();
    let app = app(work.path());
    let parent = work.path().join("site");
    std::fs::create_dir(&parent).unwrap();
    let out = parent.join("native");
    build(&app, &out, Bytecode::PlainJs).await.unwrap();
    let before = read_tree(&out);

    // The compiler writes its pid to a pipe (the event that it has started) and then never ends.
    let started = work.path().join("started");
    fifo(&started);
    let hanging = script(work.path(), "hanging-hermesc", &format!("#!/bin/sh\necho $$ > \"{}\"\nexec sleep 100000\n", started.display()));
    let cancel = Cancel::new();
    let options = NativeOptions { cancel: cancel.clone(), ..options(Bytecode::Hermes(hanging)) };
    let (app_dir, out_dir) = (app.clone(), out.clone());
    let task = tokio::spawn(async move { build_native(&app_dir, &out_dir, &options).await });

    // Opening the pipe for reading waits until the compiler opens it for writing.
    let pid = tokio::task::spawn_blocking(move || std::fs::read_to_string(started).unwrap()).await.unwrap();
    let pid = pid.trim().to_string();
    assert!(process_exists(&pid), "the compiler {pid} is not running");
    assert!(cancel.cancel());

    let error = task.await.unwrap().unwrap_err();
    assert!(matches!(error, BuildError::Cancelled), "{error}");
    assert!(!process_exists(&pid), "the compiler {pid} still runs after the cancel");
    assert_eq!(read_tree(&out), before);
    assert_eq!(names(&parent), ["native"], "a cancelled build left a directory beside the output");
}

#[tokio::test]
async fn compiler_stderr_is_cut_and_drained() {
    let work = tempfile::tempdir().unwrap();
    let app = app(work.path());
    let out = work.path().join("native");
    // 4 MB on stderr: more than a pipe holds, so a compiler whose stderr is not read to the end blocks.
    let noisy =
        script(work.path(), "noisy-hermesc", "#!/bin/sh\necho MARKER_FIRST_LINE >&2\nhead -c 4000000 /dev/zero | tr '\\0' x >&2\nexit 1\n");
    let error = build(&app, &out, Bytecode::Hermes(noisy)).await.unwrap_err();
    let BuildError::Hermes { reason } = &error else { panic!("{error}") };
    assert!(reason.contains("MARKER_FIRST_LINE"), "{}", &reason[..reason.len().min(300)]);
    assert!(reason.len() < 10_000, "the reason has {} bytes", reason.len());
    assert!(reason.contains("stderr cut"), "the reason does not say that stderr was cut: {}", &reason[reason.len().saturating_sub(300)..]);
}

#[tokio::test]
async fn plain_js_work_file_is_beside_the_output_and_gone_after_the_build() {
    let work = tempfile::tempdir().unwrap();
    let app = app(work.path());
    let parent = work.path().join("site");
    std::fs::create_dir(&parent).unwrap();
    let out = parent.join("native");
    // A compiler that records its working directory (the place of the plain JavaScript) and then compiles.
    let place = work.path().join("place");
    let recording = script(
        work.path(),
        "recording-hermesc",
        &format!("#!/bin/sh\npwd -P > \"{}\"\nexec \"{}\" \"$@\"\n", place.display(), hermesc().path.display()),
    );
    build(&app, &out, Bytecode::Hermes(recording.clone())).await.unwrap();
    let dir = PathBuf::from(std::fs::read_to_string(&place).unwrap().trim());
    assert_eq!(dir.parent().unwrap(), parent.canonicalize().unwrap(), "the plain JavaScript was not beside the output");
    assert!(!dir.exists(), "the plain JavaScript is left at {}", dir.display());
    assert_eq!(names(&parent), ["native"]);
    assert!(!out.join("bundle.js").exists());

    // A failed compile leaves no plain JavaScript either.
    std::fs::remove_file(&place).unwrap();
    let failing = script(work.path(), "failing-hermesc", &format!("#!/bin/sh\npwd -P > \"{}\"\nexit 1\n", place.display()));
    build(&app, &out, Bytecode::Hermes(failing)).await.unwrap_err();
    let dir = PathBuf::from(std::fs::read_to_string(&place).unwrap().trim());
    assert!(!dir.exists(), "the plain JavaScript is left at {}", dir.display());
    assert_eq!(names(&parent), ["native"]);
}
