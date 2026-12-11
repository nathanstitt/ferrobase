//! The native dev engine of the product (`DevNative`): its env files, its React Compiler cache, its bundle with the
//! lowering step, its errors and its stub of React Native's HMR client (spec 8 of part 5e).
#[path = "support/native_app.rs"]
mod native_app;

use ferrobase_build::{Bytecode, Cancel, DevNative, NativeOptions, NativeTask, Platform, build_native};
use native_app::{App, options};

const PLATFORMS: [Platform; 2] = [Platform::Ios, Platform::Android];

fn chunk(platform: Platform, task: &NativeTask) -> &str {
    match &task.build {
        Ok(output) => &output.chunk,
        Err(errors) => panic!("{platform}: the task failed: {errors:#?}"),
    }
}

/// Puts a top-level use of each name of `names` into `app/index.tsx`: the dead-code step keeps a value that app code
/// uses (ruling R18), so the chunk holds the value of each name.
fn use_env(app: &App, names: &[&str]) {
    let index = app.read("app/index.tsx");
    let uses: String = names.iter().map(|name| format!("(globalThis as Record<string, unknown>).{name} = process.env.{name}\n")).collect();
    app.write("app/index.tsx", format!("{index}\n{uses}"));
}

/// A guard (no red run: `DevNative::start` reads the env files of `EnvMode::Development` since Task 2).
#[tokio::test]
async fn a_dev_build_reads_the_development_env_files() {
    let app = App::new();
    app.write(".env.development", "FERROBASE_PUBLIC_X=from-env-development\n");
    app.write(".env.production", "FERROBASE_PUBLIC_X=from-env-production\nFERROBASE_PUBLIC_Y=only-in-env-production\n");
    use_env(&app, &["FERROBASE_PUBLIC_X", "FERROBASE_PUBLIC_Y"]);
    for platform in PLATFORMS {
        let (dev, task) = DevNative::start(&app.root, options(platform)).await.unwrap();
        let chunk = chunk(platform, &task);
        assert!(chunk.contains("from-env-development"), "{platform}: the value of .env.development is not in the chunk");
        for production in ["from-env-production", "only-in-env-production"] {
            assert!(!chunk.contains(production), "{platform}: the chunk has the value {production} of .env.production");
        }
        dev.close().await.unwrap();
    }
}

/// A guard (no red run, as above): a name that is not public gets no value, also when app code reads it.
#[tokio::test]
async fn a_secret_of_env_local_is_not_in_the_chunk() {
    let app = App::new();
    app.write(".env.local", "SECRET_TOKEN=local-secret-a1b2c3\nFERROBASE_PUBLIC_SEEN=public-local-value\n");
    app.write(".env.development.local", "OTHER_SECRET=local-secret-d4e5f6\n");
    use_env(&app, &["SECRET_TOKEN", "OTHER_SECRET", "FERROBASE_PUBLIC_SEEN"]);
    for platform in PLATFORMS {
        let (dev, task) = DevNative::start(&app.root, options(platform)).await.unwrap();
        let chunk = chunk(platform, &task);
        // The public value of the same file is there: the file was read.
        assert!(chunk.contains("public-local-value"), "{platform}: .env.local was not read");
        for secret in ["local-secret-a1b2c3", "local-secret-d4e5f6"] {
            assert!(!chunk.contains(secret), "{platform}: the chunk has the secret {secret}");
        }
        dev.close().await.unwrap();
    }
}

/// `Build::NativeDev` has its own key: a dev start on the cache of a `build-native` run compiles each file again, and
/// a second dev start on the same cache finds each entry of the first.
#[tokio::test]
async fn the_compiler_cache_of_dev_is_not_the_cache_of_production() {
    let app = App::new();
    let work = tempfile::tempdir().unwrap();
    let cache = work.path().join("cache");
    let production = NativeOptions {
        platform: Platform::Ios,
        minify: false,
        bytecode: Bytecode::PlainJs,
        fingerprint: None,
        env: ferrobase_build::BuildEnv::new(),
        cancel: Cancel::new(),
        react_compiler: ferrobase_build::ReactCompiler::FromApp,
        cache: Some(cache.clone()),
        watch: ferrobase_build::CompileWatch::default(),
    };
    let built = build_native(&app.root, &work.path().join("native"), &production).await.unwrap();
    let compiled = built.react_compiler.cache_misses;
    assert!(compiled > 0 && built.react_compiler.cache_hits == 0, "the production build compiled nothing: {:?}", built.react_compiler);
    let dev_options = || ferrobase_build::NativeDevOptions { cache: Some(cache.clone()), ..options(Platform::Ios) };
    let (dev, task) = DevNative::start(&app.root, dev_options()).await.unwrap();
    chunk(Platform::Ios, &task);
    let first = &task.react_compiler;
    assert_eq!((first.cache_hits, first.cache_misses), (0, compiled), "the dev start used the entries of production: {first:?}");
    dev.close().await.unwrap();
    // The cache is in use: a second dev start finds each entry of the first.
    let (dev, task) = DevNative::start(&app.root, dev_options()).await.unwrap();
    let second = &task.react_compiler;
    assert_eq!((second.cache_hits, second.cache_misses), (compiled, 0), "the second dev start: {second:?}");
    dev.close().await.unwrap();
}
