# Ferrobase

Ferrobase is a server framework for apps that run on web and native from one codebase. It is one Rust binary that stores data, syncs it to clients, runs server hooks, and builds and hosts the app.

## State: a thin slice

This repository holds a thin slice of the design. It has one example app that runs from end to end on macOS, Linux x64 and Linux arm64.

The slice has NO authentication. The client sends a user id. The server accepts that id when the user is in the table `users`; it does not verify that the client is that user. The server starts only with the flag `--insecure-dev-auth`. Use it on a development machine only. Do not use it in production.

`--dev-user <id>` adds the user `<id>` to `users` at start when it is not there. The id is a ULID (see "Ids"); the server does not start with another text. Give it once for each user. Without it, a fresh data directory has no users, and the server refuses each client with `unknown_user`.

Each user has a role. A rule reads it as `user.role`. `--dev-user <id>:<role>` creates the user with that role, or sets the role of an existing user (for example `--dev-user 06361726F6C000000000000000:admin`). `--dev-user <id>` gives a new user the role `member` and does not change the role of an existing user. A role matches `[a-z][a-z0-9_]*` and has at most 32 characters. The server reads the role when a client connects; a client that is connected keeps that role until it connects again.

The internal tables have no upgrade path between versions of the slice. The server refuses to start on a data directory whose internal tables have an older shape, and the error names the table and the missing column (for example `_tombstones` has no column "version"). Make a new data directory.

## Quick start

<!-- test: quick-start-serve -->
```bash
(cd example && pnpm install)
cargo run --release -p ferrobase -- serve --app example --data /tmp/ferrobase-data --port 4200 --insecure-dev-auth --dev-user 0616C696365000000000000000 --dev-user 0626F620000000000000000000 --dev-user 06361726F6C000000000000000:admin
```

Run these commands in the root of the repository.

The three ids are the fixed ids of the example's users Alice, Bob and Carol (`example/lib/users.ts`); an app makes a real id with `newId()`. The page maps `?user=alice` to Alice's id; with no `user` in the URL, the page is Alice's.

Open three browser windows:

- http://127.0.0.1:4200/?user=alice
- http://127.0.0.1:4200/?user=bob
- http://127.0.0.1:4200/?user=carol

A note that Alice adds appears on Bob's page. A private note stays hidden from Bob. A hook in `example/server/index.ts` trims each title. Carol is an admin: she can delete the notes of each user.

The server writes its log to stderr; stdout has only the JSON ready line. Set `RUST_LOG` to change the log filter, for example `RUST_LOG=debug` or `RUST_LOG=ferrobase_sync=debug`. The default is `info`.

The server binds to 127.0.0.1. The build of the web app runs inside the binary, so the running server needs no Node. One data directory serves one server at a time: a second `serve` with the same `--data` stops with an error.

## Build for production

```bash
./target/release/ferrobase build --app example --out dist-web
```

`build` writes a complete build to `--out`: `index.html`, `assets/` (hashed names, one chunk for each route), the files of `public/`, the server bundle in `server/` (see below), and `build.json`, which lists every file with its size and SHA-256. It also builds the schemas and loads the server code, to check them; it does not write those. No Node runs. Serve the result with `ferrobase serve --prebuilt dist-web ...`.

The server bundle is the app's server code, `<app>/server/index.ts` and what it imports, as one ES module: `server/index.js`, with its source map `server/index.js.map`. The module is never minified (the web files are, by default), so `server/index.js` holds all of the source text of the server code. The map holds no source text (no `sourcesContent`): it has only the paths and the positions. An app with no `server/index.ts` gets the same two files, from an empty module. The server never serves these two files: the static handler serves only the files that `files` of `build.json` lists, and the server bundle is not in `files`. Do not upload or publish the output directory as it is to a static host or a CDN: that host serves `server/` too. Serve the output only with `ferrobase serve --prebuilt`. A file of `public/` under `server/` is a build error (`public_file_error`). `serve` runs the server bundle: see "Server code".

| Flag | Meaning |
|---|---|
| `--app <dir>` | The app directory. |
| `--out <dir>` | The output directory. It must be absent, empty, or an earlier Ferrobase build; it is replaced only when the build succeeds. |
| `--source-maps <dir>` | Write the source maps of the web files to this directory. The output then has no map of a web file, and no `sourceMappingURL`. Default: no maps. The server bundle always has its map, `server/index.js.map`, which is never served. |
| `--no-minify` | Do not minify. |
| `--time-limit <s>` | Stop after this many seconds (a decimal is allowed; `0` is no limit; default 600). |
| `--max-memory <MB>` | A soft memory limit (see below). Default: none. |
| `--json` | Print the result as one JSON object. |

There is no module cache and no `--cache` flag. A build is fast without one: see "Numbers" below, and the design, section 6.

### What `build.json` holds

`build.json` is the manifest of the output. Its fields, in this order: `buildId`, `entry` (the entry chunk), `files` (every file that a client can get: all files except `build.json` and the server bundle, with `bytes` and `sha256`), `formatVersion` (2), `routes` (One's route key to the chunk of that route), `server` and `styles` (the stylesheets, in link order). `server` is `{ "entry": "server/index.js", "files": { ... }, "map": "server/index.js.map" }`; its `files` lists the two files of the server bundle with `bytes` and `sha256`. The `buildId` is a hash of the output (the files of `files` and of `server.files`), of the options that change the output and of the public env values. Thus one `buildId` names the client code and the server code that go together, and a change of server code alone changes it. The same app, options and public values give the same bytes and the same `buildId`, on any machine. A `build.json` of `formatVersion` 1 is refused: `serve --prebuilt` does not start, and `build` does not write into that directory (`output_older_format`). Delete the directory and build again.

### Env values

Only a name with the prefix `FERROBASE_PUBLIC_` reaches a client file. The build reads the process environment, then `<app>/.env.production`, then `<app>/.env`. The first source that has a name wins. `.env.local` and the other `.env.*` files are not read. Use a value as `process.env.FERROBASE_PUBLIC_NAME` or `import.meta.env.FERROBASE_PUBLIC_NAME`. Any other name reads as `undefined`, and the build warns (`env_not_public`) when app code uses one. Code that reads the whole `process.env` object is a build error.

### Source maps

By default the build writes no source map of a web file, and no file has a `sourceMappingURL` comment. (The server bundle always has its map, `server/index.js.map`. It holds no source text, and it is never served.) `--source-maps <dir>` writes one map for each `.js` and `.css` file into `<dir>`, outside `--out`. `ferrobase serve` also publishes no map by default. `ferrobase serve --source-maps` (a build at start, not `--prebuilt`) serves the maps at `/assets/<file>.map`. A map holds the source text of every client module that the bundle contains. Whoever can reach the server can then read that source. Use the flag for debugging only.

### Not supported in this version

- CSS modules, Sass and Less. Plain CSS and Tailwind CSS v4 (with uniwind) work.
- Tailwind plugins and `@config`. Both are build errors.
- `vite.config.ts` (or `.js`, `.mjs`) is not read. The build warns once (`vite_config_ignored`).
- Server-side rendering, static generation, API routes, middleware and a custom `+html`. The output is a single-page app.
- OTA updates (part 5c of sub-project 5), a web dev mode with file watch (part 5d), and a native dev mode (part 5e). For native bundles, see "Build a native bundle".
- Tailwind scans `app/`, `lib/` and `packages/` of the app for class names, and no other directory. Put shared components in `lib/`. Use `@source` to add a directory inside the app.

### Numbers

A generated One app of 300 routes (`crates/ferrobase-build/tests/support/generate_app.rs`: nested layouts, route groups, dynamic segments, 20 shared components, Tailwind with uniwind, images, a font, one package). One local run on an Apple M4 Pro (macOS 27, arm64), release binary, each build a new process (`cargo test --release -p ferrobase --test build_numbers -- --ignored --nocapture`; CI runs the same test on the three targets and prints the numbers; it fails on an error, not on a number):

| Measure | Value |
|---|---|
| Cold build (the first run, `durationMs` of the command) | 360 ms (935 ms wall time, with a cold file cache) |
| Second build | 354 ms |
| Peak memory (resident size) | 157,136 KiB (about 153 MiB) |
| Chunks (`.js` files) | 370 |
| Total output | 812,053 bytes in 376 files |
| Entry chunk | 265,344 bytes |
| `read_manifest` (reads and hashes every file) | 8 ms |
| Size of the release binary | 50,339,200 bytes (48 MiB) |

A server that builds at start needs about 160 MB of memory for an app of this size. These numbers come from one machine. Other machines differ.

### Output contract

- Stdout has only the result. Progress, warnings and errors in text go to stderr. The command asks nothing.
- Exit `0`: built. Stdout is the output path, or with `--json` one object: the fields of `build.json` (`buildId`, `entry`, `styles`, `routes`, `files`, `formatVersion`, `server`) and `out`, `durationMs`, `peakMemoryBytes` (the peak resident size of the process; left out where the platform gives none) and `warnings`.
- Exit `1`: failed. Stderr has one `error:` line for each error, with `file:line:column:` first when it is known (the file is relative to the app). `line` and `column` both count from 1. `column` counts characters (Unicode scalar values), not bytes. With `--json`, stdout is `{"error": {...}}`, with `code`, `message` and, when known, `file`, `line`, `column`. When there is more than one error, `errors` has all of them and `error` is the first one. The build reports at most 20 errors; `omittedErrors` counts the others, and stderr says `and N more`.
- Exit `2`: a usage error (from the argument parser). Nothing is built.
- A warning is `{ "code", "message", "file"?, "line"?, "column"? }`, on stderr as `warning: ...` and in the JSON. A `vite.config.ts`, `.js` or `.mjs` in the app gives one warning, `vite_config_ignored`: Ferrobase does not read it. The warning codes are in the table below.
- No message holds an absolute path of the build machine, except the paths that you gave on the command line (the output directory).

### Limits

- `--time-limit` stops the whole command (schemas, server code and web build). The build runs in its own task, so a limit fires also during a long step (QuickJS, Tailwind, hashing). The build asks a cancel token right before it replaces the output, so a build that a limit has stopped never changes the output: the output is as it was, the temporary directory is deleted, and the error has the code `time_limit` and names the step. A step that is still running when the limit is reported ends alone. QuickJS build code has its own limits (30 s, 64 MiB).
- `--max-memory` is a soft limit. A watchdog reads the highest resident size of the process (`getrusage`, `ru_maxrss`) every 50 ms; above the limit, the build stops with the code `memory_limit`, as for a time limit. A build can pass the limit between two samples. The resident size includes the binary and its start-up memory (about 8 MB). On a platform with no such value the flag stops with `memory_limit_unsupported`.

### Error codes

| Code | What is wrong |
|---|---|
| `syntax_error`, `unresolved_import`, `missing_export` | Rolldown found a syntax error, an import that does not resolve, or an import of a name that app code does not export. They have file, line and column. Any other Rolldown kind has its own name in lower case. |
| `css_error` | A CSS syntax error, an `@import` or `url()` that cannot be read. |
| `route_conflict`, `invalid_route_file`, `missing_platform_fallback` | The route files of `app/` that One's router cannot hold. |
| `server_code_imported`, `unsupported_import`, `file_refused` | An import that the web build refuses. `unsupported_import` is also an import inside a `data:` module: such an import has no file, so the read rule cannot judge it. |
| `env_object`, `env_file_invalid` | `process.env` read as a whole; a bad line in `.env`. |
| `tsconfig_unreadable`, `tsconfig_outside_app` | The tsconfig. |
| `tailwind_error`, `uniwind_error`, `package_missing`, `unsupported_version`, `build_script_failed` | Tailwind and uniwind (also: `DEBUG` set in the environment of a Tailwind build). |
| `public_file_error`, `route_chunk_missing`, `no_entry_chunk`, `bundler_setup_failed`, `web_build_failed` | `public/` files; the output of Rolldown. |
| `output_not_a_build`, `output_dir_invalid`, `source_maps_dir_invalid` | The output or source map directory is refused; the message names the path that is not part of a build. |
| `output_older_format` | The output directory holds a build of an older format (its `build.json` has a lower `formatVersion`). The build does not replace it. Delete the directory and build again, or choose another directory. |
| `io_error`, `app_dir_unreadable`, `random_source_failed` | A file operation or the operating system failed. |
| `schema_bundle_failed`, `server_bundle_failed`, `app_invalid`, `server_code_invalid` | A schema or the server code of a package fails to build, to evaluate or to load. |
| `time_limit`, `memory_limit`, `memory_limit_unsupported` | A limit. |
| `native_build_failed`, `native_transform` | `build-native`: Rolldown or the build's checks of the imports found errors in the native bundle; an SWC step (view-config codegen, Flow strip, worklets, block scoping) cannot read a file. |
| `stale_patch`, `patch_package` | `build-native`: one of One's dependency patches no longer applies to its package, or the version of that package cannot be read. |
| `native_asset` | `build-native`: an asset that cannot be registered or written (an image whose size cannot be read, an import of one scale such as `logo@2x.png`, two Android resources with one name). |
| `hermes` | `build-native`: the Hermes compiler did not start, failed, wrote no file, or wrote another bytecode version. |
| `fingerprint` | `fingerprint`: the fingerprint cannot be computed. `build-native` does not compute a fingerprint, so it never gives this code. |
| `native_app_name` | `build-native` and `fingerprint`: `ferrobase.nativeAppName` of `package.json` has a wrong form, or `package.json` is missing or is not valid JSON. |
| `no_hermes_compiler` | `build-native`: the binary has no Hermes compiler, and the build must write bytecode. Exit `2`. |
| `hermes_install_failed` | `build-native`: the embedded Hermes compiler cannot be written to a temporary directory. |
| `interrupted` | `build-native`: the process got SIGINT or SIGTERM. The output stays as it was, a running Hermes compiler is killed, and the temporary compiler is deleted. |

The server bundle (`<app>/server/index.ts` and what it imports) has these codes. Each message names the npm package or the file, and the first import chain from `server/index.ts`. A warning does not stop the build.

| Code | Cause | Remedy |
|---|---|---|
| `server_node_builtin` | Bundled server code imports a Node built-in module (`node:fs`, `fs`, `child_process`, and the other names of Node's list), and no package of `node_modules` has that name. The runtime of the server has no Node built-ins and no polyfills. | Remove the import, or use a package that does not need Node. When a package does it, the message names the package: replace the package. |
| `server_native_addon` | A package of the server bundle has a native addon. The message names the check that found it: `import` (a `.node` file is imported), `file` (the package holds a `.node` file), `binding.gyp`, `gypfile`, or `dependency:<name>` (a loader or builder of addons in its dependencies). The runtime cannot load native code. | Use a package in plain JavaScript in its place. |
| `server_imports_schema` | Server code imports a value from a schema module (`@ferrobase/client/schema` or a `packages/<package>/schema.ts`). An inline `import { type X }` counts as a value import. | Import the filter builders from `@ferrobase/client/filter`. Import the types of a schema with `import type { ... } from`. |
| `server_fields_stale` | Server code imports `server/ferrobase-fields.ts`, and the file is absent, or its text is not the text that `ferrobase types` writes for the schemas of the app. The message says `is absent` or `differs`. The module is code of the server bundle. | Run `ferrobase types --app <dir>` and commit the file. See "Types of the server code". |
| `server_external_import` | An import would stay in the server module as an import of another module: a URL, or a module that the build cannot bundle. The runtime gives only the module `ferrobase:server`. A `data:` import also has this code: the imports inside it would skip the rules of the server bundle. | Bundle the code: import a file of the app or a package of `node_modules`. Server code has no network, so code from a URL cannot load. |
| `server_require` | A call of `require` stays in the server module outside a `try` block: a computed name (`require(name)`), or a module that the build did not bundle. The runtime has no `require`, so the call always throws. | Import the module by a static name. If the module is optional, put the call in a `try` block. |
| `server_optional_require` | A warning, not an error. A package of the server bundle calls `require` in a `try` block for a module that the build did not bundle (an optional dependency). The call always throws on the server, so the package runs its `catch` block. The message gives the package and the name. | If the package needs that module on the server, use another package. Else no action is necessary. |
| `server_install_script` | A warning, not an error. A package of the server bundle has a `preinstall`, `install` or `postinstall` script, and no native addon. Ferrobase never runs an install script. The message gives the script and its text. | If the package needs the result of the script, it does not work on the server: use another package. Else no action is necessary. |

`build-native` can give these error codes: `native_build_failed`, `native_transform`, `unresolved_import` (and the other Rolldown kinds), `stale_patch`, `patch_package`, `native_asset`, `hermes`, `native_app_name`, `no_hermes_compiler`, `hermes_install_failed`, `interrupted`, `time_limit`, `server_code_imported`, `unsupported_import` (an import inside a `data:` module), `file_refused`, `uniwind_error`, `tailwind_error`, `package_missing`, `unsupported_version`, `build_script_failed`, `bundler_setup_failed`, `no_entry_chunk`, `output_not_a_build`, `output_dir_invalid`, `app_dir_unreadable`, `io_error`, `cancelled` and `build_task_failed`. `fingerprint` can give `fingerprint`, `native_app_name`, `file_refused` and `app_dir_unreadable`.

Warning codes:

| Code | What it says |
|---|---|
| `vite_config_ignored` | The app has a `vite.config.*` file. The build does not read it. |
| `route_warning` | A route file that One accepts but that you should look at (two groups with one URL, for example). |
| `route_without_component` | A route file has no component export. One renders nothing for it. |
| `env_not_public` | App code uses an env name that does not start with `FERROBASE_PUBLIC_`. It reads as `undefined`. |
| `style_warning` | A warning from the CSS step (Lightning CSS, Tailwind or uniwind). |
| `server_install_script` | A package of the server bundle has an install script, which Ferrobase does not run. See the table of the server bundle above. |
| `server_optional_require` | A package of the server bundle calls `require` in a `try` block for a module that the build did not bundle. See the table of the server bundle above. |
| `server_types_stale` | The app has a `server/` directory, and `server/ferrobase-env.d.ts` is absent or is not the text that `ferrobase types` writes. `tsc` checks the server code with old types. Run `ferrobase types --app <dir>`. See "Types of the server code". |
| `native_app_name_default` | `build-native`: `package.json` has no `ferrobase.nativeAppName`, so the bundle registers the app under the package name. The native binary must start the same name, or it stops at start. |

Any other warning code comes from the bundler (Rolldown's kind in lower case). Those codes are not stable.

## Serve a prebuilt build

```bash
./target/release/ferrobase serve --app example --data ./data --port 8080 --insecure-dev-auth --prebuilt dist-web
```

`--prebuilt <dir>` serves the web app and loads the server bundle from a directory that `ferrobase build` made. The server builds nothing into it at start, so a start is fast and cannot fail on a web build. `--app` is still read, for the schemas and the migrations.

- At start the server checks the directory against its `build.json`: every listed file must exist with its size and SHA-256, and no other file may be there. If one check fails, the server does not start, and the error names the file. The server writes nothing into the directory. `--source-maps` is a usage error with `--prebuilt`.
- The ready line on stdout holds the `buildId` of the build that is served.
- The server bundle (`server/index.js` and its map) is never served. A request for it gets the answer of a path that is not a file of the build (404).
- Files under `assets/` have `Cache-Control: public, max-age=31536000, immutable`. `index.html` and the files of `public/` have `no-cache`. Every file has a strong `ETag`, `If-None-Match` gives 304, and `HEAD` works. Every response has `X-Content-Type-Options: nosniff`.
- A path that is not a file of the build gets the app (`index.html`), so that client routes load by a direct URL. There are two exceptions. A path under `assets/`, and a path whose last part has an extension of a known static type (`/x.js`, `/x.JS`, `/logo.png`), get 404. A path with any other extension, or none (`/users/john.doe`, `/.env`), gets the app. A request that does not accept HTML (an `Accept` of `image/png`, for example) gets 404, not the app.
- One's client asks for small preload files under `/assets/` when a pointer moves towards a link. The server answers those requests itself, as One's own server does.

Without `--prebuilt`, `serve` builds the web app and the server bundle at start into `<data>/build`, with the same code as `ferrobase build`, but it does not minify (a development build, as the design says). Use `ferrobase build` and `--prebuilt` for a minified build.

## Build a native bundle

```bash
tools/build-hermesc.sh
cargo build --release -p ferrobase
./target/release/ferrobase build-native --app example --platform ios --out dist-ios
```

`build-native` writes the React Native bundle of the app for iOS or Android to `--out`. The bundle is Hermes bytecode (version 99), from the Hermes compiler that the binary embeds. The output directory holds `bundle.hbc` (or `bundle.js` with `--plain-js`), the assets, and `native.json`. No Node runs.

| Flag | Meaning |
|---|---|
| `--app <dir>` | The app directory. |
| `--platform <ios\|android>` | The platform. Another name is a usage error (exit `2`). |
| `--out <dir>` | The output directory. It must be absent, empty, or an earlier native build. It is replaced only when the build succeeds. |
| `--no-minify` | Do not minify. |
| `--plain-js` | Write plain JavaScript (`bundle.js`), not bytecode. This flag does not need the Hermes compiler. |
| `--fingerprint <text>` | A fingerprint of the native code of the app. The build writes it to `native.json`, and it is part of the bundle id. |
| `--time-limit <s>` | Stop after this many seconds (a decimal is allowed; `0` is no limit; default 600). The error has the code `time_limit`, the output stays as it was, and a running Hermes compiler is killed. As for `build`. |
| `--json` | Print the result as one JSON object. |

- Exit `0`: built. Stdout is the output path, or with `--json` one object: `bundleId`, `platform`, `bytecodeVersion` (`null` with `--plain-js`) and `files`.
- Exit `1`: failed. The errors are as for `build` (stderr, and `{"error": {...}}` with `--json`). A failed Hermes step has the code `hermes`.
- Exit `2`: a usage error, or bytecode from a binary that has no Hermes compiler. Then the message tells you to run `tools/build-hermesc.sh` or to use `--plain-js`.
- `native.json` holds `bundleId`, `bytecodeVersion`, `files` (each with its size and SHA-256), `fingerprint`, `formatVersion`, `launch` (`bundle.hbc` or `bundle.js`) and `platform`.
- The bundle id is a SHA-256 of the build options, the Hermes version, the fingerprint, the assets and the plain JavaScript of the bundle. It is not a hash of the bytecode. Thus the same app gives the same bundle id on each machine, also when two compilers write different bytes.
- An import of an asset gives an asset of the bundle. The accepted types are the asset types of the web build (`png jpg jpeg gif webp avif svg ico`, `woff woff2 ttf otf eot`, `mp4 webm mp3 wav ogg` and `pdf`) and `bmp`, as Metro accepts it. The bundle records the width and height of a PNG, JPEG, GIF, WebP or BMP image. An `svg` import is not supported on native: React Native needs the size of an image, and the build cannot read the size of an SVG file. Such an import is the error `native_asset`. iOS gets `assets/<path>` with the scales 1, 2 and 3. Android gets `drawable-<density>/` for a type that Android loads as a drawable, and `raw/` for another type. An asset that the build cannot read or write is the error `native_asset`.

### The Hermes compiler

`tools/build-hermesc.sh` builds the Hermes compiler from source into `target/hermesc/hermesc`. The next `cargo build` of `ferrobase` embeds it.

- The script needs git, CMake, Ninja and a C++ compiler. It works on macOS and Linux.
- When the compiler is present, writes bytecode version 99 and matches the stamp, the script changes nothing. Then the next `cargo build` does not build `ferrobase` again.
- The compiler is in `target/`. Thus `cargo clean` deletes it. After a `cargo clean`, run the script again.
- Cargo sees a new compiler through the stamp `target/hermesc/hermesc.stamp`. The script writes the stamp when it installs a compiler, or when the stamp does not match the compiler that is there. Then the next `cargo build` builds `ferrobase` again and embeds the compiler.
- Cargo also watches the compiler file itself when it was there at the last build. So a compiler that you put there by hand, with a newer modification time, is seen at the next `cargo build`. Cargo does not see it when no compiler was there at the last build, or when the copy keeps a modification time that is older than the last build (`cp -p`). Then run the script.
- `FERROBASE_HERMESC=<path>` at build time embeds that file, not `target/hermesc/hermesc`. A relative path is relative to the workspace root. A path that is not a file stops the build.

### What CI proves

CI builds the Hermes compiler with the script on Linux x64, Linux arm64 and macOS (the compiler is cached). On each of the three targets the job `build-numbers` builds the generated app of 300 routes (see "Numbers") for iOS and Android as bytecode, with `cargo test --release -p ferrobase --test native_numbers -- --ignored --nocapture`. The job `native-id-agree` fails when the bundle id of a platform is not the same on the three targets. It also prints whether `bundle.hbc` has the same SHA-256 on the three targets. It does not fail on that.

Result of the first full run: the bytecode is byte-equal on the three targets. The compiler binaries are different on each target, but `bundle.hbc` has the same SHA-256 on Linux x64, Linux arm64 and macOS arm64, for iOS and for Android.

### The fingerprint

```bash
./target/release/ferrobase fingerprint --app example --platform ios
```

`fingerprint` prints the runtime fingerprint of the app's native binary for one platform: 20 hex characters. A bundle runs in a binary only when both have the same fingerprint. Give the value to `build-native --fingerprint` and write it as the binary's `runtimeVersion`. A change of JavaScript only does not change the value. A change of native code does.

| Flag | Meaning |
|---|---|
| `--app <dir>` | The app directory. |
| `--platform <ios\|android>` | The platform. Another name is a usage error (exit `2`). |
| `--json` | Print one JSON object: `fingerprint`, `platform`, `bytecodeVersion`, `inputs` (the input lines, sorted) and `packages` (`name`, `version`, `nativeFiles`). |

Exit `0`: done. Exit `1`: failed, for example with the code `fingerprint`, `native_app_name` for a `ferrobase.nativeAppName` of a wrong form, or `file_refused` for a listed file that the read rule refuses. Exit `2`: a usage error.

The inputs, one line each:

- the platform, the Hermes bytecode version of the binary's compiler, the version of React Native and of its Hermes engine;
- the native app name: `ferrobase.nativeAppName` of `package.json`, or the package name when that key is not set (see "The `ferrobase` key of `package.json`"). The binary starts the component of this name, so a binary and a bundle with different names must not have the same fingerprint;
- each `vite.config.*` file of the app (One writes `Info.plist` and the Android manifest from it);
- each package that React Native links for the platform: the app's `dependencies`, `peerDependencies` and `devDependencies`, and One's `bundledNativePackages`. A package has native code for iOS when it has a root `*.podspec`, for Android when it has `android/build.gradle` or `.kts`. Its line holds its name, its version and a hash of its native files and root build files;
- the app's `package.json` key `op-sqlite`, and the files below `c_sources/` when that key sets `tokenizers`;
- each pnpm patch (`patchedDependencies`) of React Native or of a package with native code, from the app and from the pnpm workspace root above it;
- each file that the app lists in `ferrobase.nativeFiles` of `package.json` (see "The `ferrobase` key of `package.json`").

Not read: a package's own `react-native.config.js` (it is JavaScript, and the build runs none). On Android, `c_sources/tokenizers.h` is an input when it exists: commit it, or the value differs before and after the first `pod install`.

### Styles on native

With uniwind, `build-native` makes the CSS entry into uniwind's native style module. The module is byte-equal to the module of uniwind 1.14.0's Metro transformer, for iOS and for Android (`crates/ferrobase-build/tests/uniwind_native.rs`). `react-native` imports resolve to uniwind's components, as uniwind's Metro resolver does.

- Tailwind compiles with the version that uniwind's own `@tailwindcss/node` depends on (4.3.3 for uniwind 1.14.0), not the app's `tailwindcss`. It scans the directory of the CSS entry, as uniwind does. The scan, for native and for web, does not read a directory that holds a `native.json` or a `build.json` at its top: an earlier output of `build-native` or `build` in the app does not change the next build.
- Every other `.css` file is an empty module. An app without uniwind gets an empty module for each CSS file.
- A CSS form that uniwind's Lightning CSS (1.30.1) rejects is a build error that names the rule. Move such a rule into a CSS file that only the web build loads.
- uniwind's build code runs in QuickJS. It gets a `Function` constructor: a body runs in a second sandbox with no host function, no clock and no random source, and gives back only a JSON value. The limit is 64 MiB for each of the two sandboxes, and one time limit for both.

### The `ferrobase` key of `package.json`

```json
{ "ferrobase": { "nativeAppName": "Fixture", "nativeFiles": { "ios": ["ios-extra/Config.plist"], "android": ["android-extra"] } } }
```

`nativeAppName` is the name under which the bundle registers the app. The name must be `native.app.name` of `vite.config.ts`: the native binary starts the component of that name. Ferrobase does not read `vite.config.ts`. Without the key, the bundle uses the package name, and `build-native` gives the warning `native_app_name_default`; a binary that starts another name stops at start. A key of a wrong form, and a `package.json` that is missing or not valid JSON, are the error `native_app_name`. `build-native --json` also has `warnings`.

`nativeFiles` lists, for each platform, files that are inputs of the fingerprint. A path is a file or a directory in the app. A listed directory adds each file below it. Use this key for native config that One's config cannot express (for example Android's network security config). A listed path that does not exist is the error `fingerprint`.

### Native e2e (local)

`e2e-native/` proves the bundle of `build-native` in a release binary on the iOS simulator and the Android emulator, with Maestro flows. It is a local command on macOS, not a CI job.

```bash
(cd e2e-native/fixture && pnpm install --frozen-lockfile)
e2e-native/build-binaries.sh ios
JAVA_HOME=<JDK 17> e2e-native/run.sh ios
JAVA_HOME=<JDK 17> ANDROID_HOME=<Android SDK> e2e-native/build-binaries.sh android
JAVA_HOME=<JDK 17> ANDROID_HOME=<Android SDK> e2e-native/run.sh android
```

- `build-binaries.sh` builds the fixture's release binary with Xcode or Gradle. It embeds the bundle of `build-native`, not a Metro bundle. It needs about 18 GB of free disk.
- `run.sh` builds the bundle with no Node on `PATH`, puts it into a copy of the binary, starts the device with no window, and runs the flows. `run.sh ios smoke gesture` runs only these flows. The last line is `<platform>: <n> checks ok, <m> failed`.
- `run.sh` stops and names `build-binaries.sh` when the binary is missing or stale: when its runtime version is not the current fingerprint, or (Android) when an asset of the build is not a resource of the APK. A change of JavaScript only needs no new binary.
- Maestro runs the flows. It needs a JDK 17 in `JAVA_HOME`.
- The header comments of the two scripts give the tools, the environment variables and each step.

Result: a whole run is 21 steps and 180 checks. Two runs passed on each platform (iPhone 17 Pro Max simulator, iOS 26.5; Android emulator `Medium_Phone`). Not proved:

- a real phone;
- react-native-maps (not in the fixture);
- the gesture-handler patch in a release binary (gesture-handler 3.5.0 calls the patched function only in a development build);
- the stale check with a real stale binary;
- the Android path that finds an app that died by a crash (the ActivityManager death line, `FATAL EXCEPTION`): only an app that `am force-stop` stopped was tried;
- a crash during a flow that a restart hides: the app can crash and start again before the step's mark line, and then the step can pass.

## Change the schema

Each package keeps its tables in `packages/<package>/schema.ts` and its migrations in `packages/<package>/migrations/`.

The `ferrobase` commands below are run in the root of the repository, on the example app (`--app example`). Each command takes `--app <dir>`, the directory of the app. Before you start:

1. Build the binary: `cargo build --release -p ferrobase`. The binary is `./target/release/ferrobase`. You can also put it on your `PATH`.
2. Install the packages of the app: `(cd example && pnpm install)`. The commands read `schema.ts` with the schema builder from `example/node_modules`.

To change the tables:

1. Edit `example/packages/<package>/schema.ts`.
2. Run `./target/release/ferrobase migrate generate --app example --package <package> --name <what>`. It writes `example/packages/<package>/migrations/NNNN_<what>.sql` with the next number and prints its path. When the migrations and the schema already agree, it prints `no changes` and writes nothing.
3. Read the file. Commit it with the change of `schema.ts`.
4. Run `./target/release/ferrobase types --app example`. It writes the types of the server code again (see "Types of the server code"). Commit the files that it changed.

The server applies pending migrations at the next start. It refuses to start when the tables and the schema disagree.

`--name` is one or more of `a-z`, `0-9` and `_`. `--dry-run` prints the file and writes nothing.

### Decisions

The generator does not guess. When a change can lose data or has two meanings, it writes nothing, exits with code 3, and prints the flags of each alternative. Run the command again with the flags of one alternative for each path. Each flag can be given more than once.

- `--rename notes.title:notes.name`: the field `title` is now called `name`. Its values are kept. `--rename notes:memos` renames a collection.
- `--allow-drop notes.title`: remove the field and its values. `--allow-drop notes` removes a collection.
- `--backfill notes.priority=0`: the value that the migration writes into rows that need one. The value is a JSON literal; other text is a text value.
- `--allow-cast notes.count`: change the type of the field and convert each value.
- `--allow-lossy notes.count`: the conversion can lose values. Give it with `--allow-cast`.

### Exit codes and JSON

- `0`: success.
- `1`: failure. The error is on stderr.
- `2`: a usage error, such as a missing argument.
- `3`: the change needs a decision (`migrate generate` only).

Each `migrate` command has `--json`. Then stdout holds one JSON document with a `status` field, also for an error: `{"status":"error","message":"..."}`. Without `--json`, stdout holds only the result. Logs go to stderr at level `warn`; `RUST_LOG` changes the level.

### Other commands

In these commands, `ferrobase` is `./target/release/ferrobase` or the binary on your `PATH`.

- `ferrobase migrate check --app example` compares the migration files of each package with its `schema.ts`. It prints each difference and the `generate` command to run, and exits with code 1. It reads no data directory. CI runs it on the example.
- `ferrobase migrate status --app example --data <dir>` lists the applied and the pending migrations of each package. It reads the database and does not lock it, so it runs beside a server.
- `ferrobase migrate down --app example --data <dir> --package <package> --to <name>` reverses the migrations after `<name>`. `--to none` reverses all migrations of the package. It locks the data directory, so it cannot run beside a server. The next start applies the reversed migrations again. To keep them out, delete their files and undo the change of `schema.ts`.
- `ferrobase schema print --app example --package <package>` prints the compiled schema of a package as JSON. `--pretty` indents it. `ferrobase schema print --core` prints the core schema that the binary contains.
- `ferrobase data new-id --data <dir>` writes a new database id (see "Restore a data directory").

### Types of the server code

`ferrobase types --app <dir>` writes two files in `<dir>/server/`. It makes the directory when it is absent.

- `ferrobase-env.d.ts`: the declaration file. It gives the types of `ferrobase:server` (from `@ferrobase/client/server`) the list of the schemas of the app. `tsc` reads it.
- `ferrobase-fields.ts`: the field references of each collection, also of the core collections. Server code imports `fields` from it and gives a field reference to the filter functions: `eq(fields['notes/notes'].owner, user.id)`. A `json` field has no field reference.

Run the command after each change of a `schema.ts`. It writes only a file whose text changed, and prints the path of each file that it wrote, one on each line. When the files are current, it prints nothing. Exit codes: `0` done, `1` the app does not load or a file cannot be written, `2` a usage error.

Commit the two files. They are source files of the app: `tsc` and the build read them, and a build from a new clone must find them. The text depends only on the schemas: the same schemas give the same bytes on each machine (fixed order, LF line ends, no time, no path of the machine). Do not edit them: the next run of the command writes them again.

Do not format the two files. Exclude them from your formatters: for example, add `server/ferrobase-*` to `.prettierignore`, and to `files.includes` of `biome.json` as `!server/ferrobase-*`. A formatter changes their bytes (quotes, commas, line breaks), and the checks below then find them not current.

A file that differs only because its lines end in CRLF (a Git checkout with `core.autocrlf=true`) is current: the checks read each CRLF as LF, and `ferrobase types` does not write the file again.

The commands check the two files:

- `ferrobase build` writes nothing in the app. When the app has a `server/` directory and `ferrobase-env.d.ts` is absent, cannot be read, or is not current, the build gives the warning `server_types_stale` and continues. When server code imports `ferrobase-fields.ts` and the file is absent or not current, the build fails with `server_fields_stale`. A file that is not current only because of a change by hand counts as not current. The message of each gives the command to run, with the `--app` value that you gave.
- `ferrobase serve` without `--prebuilt` writes the two files at start, before it builds, when their text changed. It writes nothing for an app with no `server/` directory: that app has no server code. When it cannot write the files (for example, the app directory is read-only) and the build needs the field module, the server does not start: run `ferrobase types --app <dir>` on a copy of the app that you can write, or serve a build with `--prebuilt`. When the build does not need the files, the server starts and logs one warning with the command to run. With `--prebuilt` it writes nothing in the app.
- `ferrobase build-native` does not check them: the native bundle holds no server code.

## Use a collection in the app

The app imports a package's `schema.ts` for its types. Client code has no generated type files.

```ts
import { connect, ferrobaseCollection, type FerrobaseRow, newId } from '@ferrobase/client'
import { createCollection } from '@tanstack/react-db'
import schema from '../packages/notes/schema'

const connection = connect({ url: 'ws://127.0.0.1:4200/ws', userId: '0616C696365000000000000000' })
export const notes = createCollection(ferrobaseCollection({ connection, package: 'notes', collection: schema.notes }))
export type Note = FerrobaseRow<typeof schema.notes> // { id; title; private; owner; readonly _version }

notes.insert({ id: newId(), title: 'Milk', private: false, owner: '0616C696365000000000000000' })
```

- The address on the wire is `<package>/<collection>`, here `notes/notes`. Leave out `package` for a core collection such as `users`.
- An insert takes `InferInsert`: a field with a default, or a field that can hold `null`, can be left out. A field whose value is `undefined` counts as left out, also in an update. The new row shows the defaults at once.
- `_version` comes from the server. A write never sends it, so a row read from the collection can be spread into an update.
- To read related rows with a list (joins, includes, `expand`), make the collections with `createFerrobaseCollection` in place of `createCollection(ferrobaseCollection(...))`. See "Related rows".
- A value that the schema refuses (an unknown field, `null` for a required field, an enum value outside the list, an `int` or a `date` that is not an integer in its range) rejects the write with `invalid_row` before it leaves the client.

A hook of the server code gets its row type from `ferrobase types`: see "Server code".

A row passes through a hook as JavaScript values. An `int` and a `date` are safe integers, so they stay exact. In a `json` value, the hook gets back normalized number text (`1.50` becomes `1.5`), and object keys that look like integers move first (`{"b": 1, "2": 2}` becomes `{"2": 2, "b": 1}`). A collection with no hook keeps the text and the key order that the client sent. The server refuses a `json` number that a JavaScript number cannot hold exactly: a number that is not finite, or an integer outside ±9007199254740991.

## Ids

- **The format.** The `id` of every row, and so every user id, is a ULID: 26 characters of Crockford base 32 in upper case, the first one `0` to `7` (`^[0-7][0-9A-HJKMNP-TV-Z]{25}$`). It holds 48 bits of time in milliseconds, then 80 random bits.
- **Who makes it.** The client: `newId()` of `@ferrobase/client`. The server makes no id.
- **The server refuses another text.** An insert with an id that is no ULID gets `invalid_row` ("the id must be a ULID (26 characters, upper case)"); a lower-case ULID is refused too. A `hello` whose user id is no ULID gets `invalid_message`, and the socket closes with 4002. An update or a delete of a row that exists is not checked again, and a text in a filter or a rule is not checked.
- **Ids sort by creation time.** Inside one millisecond, the ids of one client still sort in the order that it made them.
- **An id shows its creation time** to each user who sees the id. A client can get the id of a row that it cannot read (a delete, or a row that left its filter), so it can also learn when that row was made.

## Rules

Each collection has four row rules: `read`, `create`, `update` and `delete`. A missing rule denies. A rule is a condition on the row and the user. Rules run on the server only; they are not in the database, so a change of a rule needs no migration.

An update or a delete of a row that the user cannot read fails with `not_found`, the same answer as for a row that does not exist. So a user cannot learn that such a row exists. The `update` and `delete` rules therefore apply only to rows that the user can read: give a user who must change a row a `read` rule that lets the user read it. A row that the user can read and may not change fails with `rule_denied`.

A row rule can read the role of the user:

<!-- test: readme-rules -->
```ts
const notes = collection({
    fields: { owner: relation('users', { required: true }) },
    rules: { delete: (note) => or(eq(note.owner, user.id), eq(user.role, 'admin')) },
})
```

`inList` is true when a field equals one of the values:

<!-- test: readme-rules -->
```ts
const tickets = collection({
    fields: { owner: relation('users', { required: true }), state: enumOf(['draft', 'open', 'closed'], { default: 'draft' }) },
    rules: { read: (ticket) => or(eq(ticket.owner, user.id), inList(ticket.state, ['open', 'closed'])) },
})
```

`exists` is true when at least one row of another collection meets the condition. `exists` needs the definition of the other collection, so declare the collections as constants before `defineSchema`:

<!-- test: readme-rules -->
```ts
const projects = collection({ fields: { name: text({ required: true }) }, rules: { read: () => and() } })
const members = collection({
    fields: { project: relation('projects', { required: true }), user: relation('users', { required: true }) },
    rules: { read: (m) => eq(m.user, user.id) },
})
const tasks = collection({
    fields: { project: relation('projects', { required: true }), title: text({ required: true }) },
    rules: { read: (task) => exists(members, (m) => and(eq(m.project, task.project), eq(m.user, user.id))) },
})
export default defineSchema({ projects, members, tasks })
```

The other collection can be a collection of the same package, or `core.users` (from `@ferrobase/client/schema`). Its own read rule does not apply: the condition says which rows count. When a rule of a collection uses `exists` on that same collection, TypeScript cannot infer the type of the rule function. Write the return type: `read: (row): RuleExpr => exists(slots, ...)`.

`fieldRules` gives one field its own read rule and write rule:

<!-- test: readme-rules -->
```ts
const staff = collection({
    fields: { owner: relation('users', { required: true }), salary: int() },
    fieldRules: {
        owner: { write: () => eq(user.role, 'admin') },
        salary: { read: (row) => or(eq(row.owner, user.id), eq(user.role, 'admin')), write: () => eq(user.role, 'admin') },
    },
    rules: { read: () => and(), update: () => and() },
})
```

A field that a field read rule names decides who can read the protected field, so it needs its own write protection. Here every user may update the row: without the write rule on `owner`, any user could set `owner` to the own id and then read `salary`.

- A user who fails the read rule of a field gets the row without that key. The row type marks the field as optional (`salary?: number | null`). When a change of the row makes the field visible or hidden for a user, the user gets the new row.
- The write rule is checked only when a write changes the value of the field. A client can send back a row that it read. A denied write is `rule_denied`, and the message names the field. For a user who cannot read the field, each write that holds the field is checked, also when it holds the current value: the rule tells the user nothing about the value. (A user who cannot read the row gets `not_found` before this check.)
- Row rules and hooks see every field.

Limits:

- `exists` is one level deep: there is no `exists` inside an `exists`.
- The condition of an `exists` is equalities joined by `and`, at most 8 of them. A rule has at most 4 `exists`.
- `exists` is not allowed in a field rule or in a client filter.
- `inList` takes at most 100 values. `inArray` in a live query filter has the same limit.
- A subscription holds at most 10 000 rows, for every collection. A larger result is refused with `too_many_rows`; narrow the filter, or use `orderBy` and `limit` (see "Ordered and limited queries"). Any user who can add rows that another user can see can push that user's unfiltered subscription over 10 000 rows, so an app with a large collection must subscribe with a filter or a limit.
- A connection holds at most 100 subscriptions. A subscription beyond them is refused with `too_many_subscriptions`.
- A field rule cannot name a field that has a read rule, itself included.
- A unique index cannot hold a field that has a read rule.
- A client filter sees a hidden field as null.
- The server reads the role at `hello` and keeps it for the connection. A user gets a new role at the next connect.
- In the two checks of an update, an `exists` on the rule's own collection leaves out the row that is updated. The create check, the delete check and reads count every row. This applies to every `exists` on the rule's own collection, also a positive one: for "I have a post in this thread" on update, write `or(eq(post.user, user.id), exists(posts, (o) => and(eq(o.thread, post.thread), eq(o.user, user.id))))`, so that the row itself counts through the first part.

When the server ends a live subscription after its first rows (`too_many_rows` when other users' writes take it past 10 000 rows; also `too_many_subscriptions` or `storage` at its `sub` after a reconnect), see "Sync errors" below. A refusal of the first `sub` rejects the load of the live query instead.

The adapter syncs on demand: a collection that no live query reads holds no rows, so an update or a delete through it finds no row. Write through a collection that a live query is reading, or call `preload()` on a live query of it first.

### Rules and null

A condition is true, false or unknown. A rule allows only when its condition is true. A filter keeps a row only when its condition is true. Unknown allows nothing and keeps nothing.

- A comparison (`eq`, `ne`, `lt`, `lte`, `gt`, `gte`) with a field that is null is unknown.
- `inList` on a field that is null is unknown.
- `not` of unknown is unknown. `and` is false when a part is false, else unknown when a part is unknown. `or` is true when a part is true, else unknown when a part is unknown.
- `isNull(x)` is the only test for null. It is never unknown. `not(isNull(x))` is true when `x` has a value.

So these rules deny a row where the field is null. Write the last column to keep the result of before:

| Rule | Before, on a null field | Now, on a null field | Builder form of the rewrite | Write this to keep the result of before |
|---|---|---|---|---|
| `ne(row.owner, user.id)` | allow | deny | `or(isNull(row.owner), ne(row.owner, user.id))` | `{"_or": [{"owner": {"_is_null": true}}, {"owner": {"_neq": {"_user": "id"}}}]}` |
| `not(eq(row.locked, true))` | allow | deny | `or(isNull(row.locked), eq(row.locked, false))` | `{"_or": [{"locked": {"_is_null": true}}, {"locked": {"_eq": false}}]}` |
| `not(inList(row.state, ['done']))` | allow | deny | `or(isNull(row.state), not(inList(row.state, ['done'])))` | `{"_or": [{"state": {"_is_null": true}}, {"state": {"_nin": ["done"]}}]}` |
| `eq(row.a, row.b)`, both null | allow | deny | `or(eq(row.a, row.b), and(isNull(row.a), isNull(row.b)))` | `{"_or": [{"a": {"_eq": {"_field": "b"}}}, {"_and": [{"a": {"_is_null": true}}, {"b": {"_is_null": true}}]}]}` |
| `eq(row.owner, user.id)` | deny | deny | no change | no change |

The four rewritten rules in the builder:

<!-- test: readme-rules -->
```ts
const tasks = collection({
    fields: { owner: text(), locked: bool(), state: enumOf(['open', 'done']), a: text(), b: text() },
    rules: {
        read: (row) => or(isNull(row.owner), ne(row.owner, user.id)),
        create: (row) => or(isNull(row.locked), eq(row.locked, false)),
        update: (row) => or(isNull(row.state), not(inList(row.state, ['done']))),
        delete: (row) => or(eq(row.a, row.b), and(isNull(row.a), isNull(row.b))),
    },
})
```

- A field with `required: true` is never null, so a rule on such a field does not change.
- A field that the user cannot read is null to the server in a filter. So `ne`, `not(inList(...))` and `not(gt(...))` on such a field keep no row. The client's row has no such field, so `isNull` on it does not give the same rows on the server and in the live query (see "Known limits" in "Filters and rules as JSON"). For such a field, use `or(isNull(x), isUndefined(x))`.
- A rule cannot hold a `null` literal. `defineSchema` refuses `eq(x, null)`, each other comparison with `null`, and `inList` with `null` in its list, with the hint `use isNull(x), or not(isNull(x))`. The server refuses the same JSON forms (see "Filters and rules as JSON").

`exists` is never unknown: it is true when a row of the other collection matches, else false. A pair of `exists` is null-safe: a null matches a null, and a null does not match a value. So a pair does not mean the same as `eq`. The reason: `not(exists(...))` is true when no row matches. If a pair with a null stopped matching, `not(exists(...))` would allow more. Example: the create rule of `bookings` is `not(exists(bookings, (b) => and(eq(b.room, booking.room), eq(b.hour, booking.hour))))`, and a stored row is `{room: 'A', hour: null}`. A second row `{room: 'A', hour: null}` is denied, because the pair `hour` matches null with null (`bookings_with_a_null_hour_stay_denied` in `crates/ferrobase-data/tests/exists.rs`).

The change to three values never allows more. For each row rule, each field rule and each value that is shown: when a rule is true now, it was also true with two values. A rule can deny more; it cannot allow more. A field is shown only when its read rule is true, so no hidden value is shown. `a_tree_that_is_true_now_was_true_before` (`crates/ferrobase-data/tests/expr_differential.rs`) and `a_rule_with_exists_never_allows_more` (`crates/ferrobase-data/tests/exists.rs`) prove it on random rules.

A filter on a field with a read rule is outside this claim. Such a filter can match more of the rows that the user can already read, and the value stays hidden. Example: the read rule of `secret` is `ne(row.owner, user.id)`, and `owner` is null. With two values the rule was true, and the user saw `secret`. Now the rule is unknown, `secret` is hidden, and on the server the filter `isNull(row.secret)` keeps the row (the live query does not show it: see "Known limits"). The row rule already lets the user read that row. `a_filter_on_a_masked_field_can_match_more_and_shows_no_value` (`crates/ferrobase-data/tests/expr_differential.rs`) pins this.

## Filters and rules as JSON

The builders write each rule, and each `where` of a live query, as JSON in the spelling of Hasura. You see this form in `ferrobase schema print`, in the compiled schema, and in the `where` of a `sub` or `agg` frame. The full grammar is in [spec 2b revised, section 5](docs/specs/2026-12-04-sync-2b-keys-and-filter-spelling-design.md#5-the-format).

A condition is a JSON object. Its value is true, false or unknown (see "Rules and null"). A filter keeps a row, and a rule allows, only when the value is true. The object is true when ALL its entries are true. `{}` is true.

| Key | Value | Meaning |
|---|---|---|
| `<field>` | an object of operators | each operator holds for the field |
| `_and` | a list of conditions | false when a part is false; else unknown when a part is unknown; else true. `[]` is true |
| `_or` | a list of conditions | true when a part is true; else unknown when a part is unknown; else false. `[]` is false |
| `_not` | a condition | true becomes false, false becomes true, unknown stays unknown |
| `_user` | `{"id": {operators}}`, `{"role": {operators}}`, or both | the operators hold for that value of the user. Rules only. |
| `_exists` | `{"_collection": ..., "_on": {...}}` | at least one row of the other collection matches. Row rules only. |

| Operator | Value | Meaning |
|---|---|---|
| `_eq`, `_neq` | an operand | equal; not equal. Unknown when an operand is null |
| `_gt`, `_gte`, `_lt`, `_lte` | an operand | greater; greater or equal; less; less or equal. Unknown when an operand is null |
| `_in`, `_nin` | a list of at most 100 literals, none of them `null` | in the list; not in the list. Unknown on a field that is null |
| `_is_null` | `true` or `false` | the field is null; the field is not null. Never unknown; the only test for null |

A field with two or more operators means "all of them". An operand is a literal (text, a number or a boolean), `{"_field": "<name>"}` (another field of the same row), or `{"_user": "id"}` or `{"_user": "role"}` (a value of the user; rules only).

Examples:

```json
{"private": {"_eq": false}}
{"_or": [{"private": {"_eq": false}}, {"owner": {"_eq": {"_user": "id"}}}]}
{"_or": [{"owner": {"_eq": {"_user": "id"}}}, {"_user": {"role": {"_eq": "admin"}}}]}
{"state": {"_in": ["draft", "open"]}, "due": {"_gte": 20261201, "_lt": 20270101}}
{"_not": {"author": {"_is_null": true}}}
{"starts": {"_lt": {"_field": "ends"}}}
```

`_exists` in a row rule: the key of each entry of `_on` is a field of the other collection. The value is an operand; a value is never a `null` literal. When the value of the row's field is null, the pair matches a null of the other collection. Each entry is an equality, and all entries must hold. `_exists` is never unknown. `_collection` is a collection of the same package, or `core/users`. `_on` has 1 to 8 entries. The read rule of the other collection does not apply.

```json
{"_exists": {"_collection": "members", "_on": {"project": {"_field": "project"}, "user": {"_user": "id"}}}}
```

A rule for all users, and a rule for no user:

```json
{}
{"_or": []}
```

The builder writes `and()` as `{}` and `or()` as `{"_or": []}`. A missing rule also denies.

The server refuses these forms. The message names the key:

- A key that is two times in one object. So an `_exists` names a field of the other collection only one time in `_on`. For two conditions on one field, use two `_exists` in an `_and`.
- `{"_eq": null}`, and each other comparison with `null`. Use `{"_is_null": true}`.
- `null` in a list of `_in` or `_nin` (`a list cannot hold null: use "_is_null"`), and `null` as a value of `_on` (`a pair of "_on" cannot hold a null literal: compare with a field of the row or a user value`).
- A field with no operator: `{"a": {}}`.
- `_in` and `_nin` under `_user`.
- A field name that does not match `^[a-z][a-z0-9_]*$`, and a key that starts with `_` and is not in the tables above.
- These names of Hasura, as "not supported": `_like`, `_nlike`, `_ilike`, `_nilike`, `_similar`, `_nsimilar`, `_regex`, `_nregex`, `_iregex`, `_niregex`, `_contains`, `_contained_in`, `_has_key`, `_has_keys_any`, `_has_keys_all`, `_ceq`, `_cne`, `_cgt`, `_clt`, `_cgte`, `_clte`.

A message shows a key of the input as JSON text, cut to 64 characters.

A number that is not finite, such as `1e400`, fails before the server reads the keys, and the message names no key. In a frame, the whole frame fails with `invalid_message`. In a compiled schema, the whole parse of the schema fails.

The JSON form has no comparison of two literals. A rule that compares two literals, such as `eq(1, 1)`, is refused when the schema is compiled ("compare a field or a value of the user"). In the `where` of a live query, the client computes such a comparison by the server's rules before it sends the filter: true becomes `{}`, and false becomes `{"_or": []}`. The two literals must be of one kind (see "Kinds" below).

A comparison with a null literal in the `where` of a live query is unknown for each row. The client replaces it by a constant that gives the same rows: false under an even number of `not`, true under an odd number. A `null` in the list of `inArray` is removed. So `eq(row.parent, selectedId)` gives no row while `selectedId` is null. These are the rows that TanStack DB shows for the same `where`.

A value that is `undefined` at run time is the same as `null`, because TanStack DB reads both as unknown. An example is `selectedId` from `useState<string>()` before the user selects a row:

- In a comparison, the client replaces it by the same constant as a null literal. `eq(row.parent, selectedId)` gives no row, and `not(eq(row.parent, selectedId))` also gives no row.
- In the list of `inArray`, the client removes it.
- When the whole list of `inArray` is `undefined` (or `null`), the client sends the empty list. `inArray(row.state, states)` then gives no row, and `not(inArray(row.state, states))` gives each row where `state` has a value. TanStack DB reads a list that is not an array in the same way.

### Where Ferrobase differs from Hasura

Ferrobase and Hasura use the three-valued logic of SQL.

| Case | Ferrobase | Hasura |
|---|---|---|
| An ordering of values of two kinds | false | no match, or a cast |
| `_eq: null` | refused | refused |
| `null` in an `_in` list | refused | accepted, and can never match |
| A field compared with a field | `{"_eq": {"_field": "b"}}` | `_ceq: "b"` |
| A value of the user | `{"_user": "id"}` | the text `"X-Hasura-User-Id"` |

**Null.** The server gives the same rows as TanStack DB 1.0.0-rc.1.6 for each `where`, also when a value is null, except in the known limits below. `client/tests/collection.test.ts`, `client/tests/null-fold.test.ts` and the shared vectors (`the_vectors_file_holds_what_eval_and_sqlite_give` in `crates/ferrobase-data/tests/expr_differential.rs`) prove it.

**Kinds.** In the `where` of a live query, each value has a kind: text, number or boolean.

| Field type | Kind |
|---|---|
| `text`, `enumOf`, `relation`, and `id` | text |
| `int`, `real`, `date` | number |
| `bool` | boolean |
| `json` | none: the field cannot be in a filter |

A literal has the kind of its JavaScript type. A `null` literal has no kind, so it goes with each kind. TanStack DB compares values of two kinds with JavaScript's rules, which change a value to another kind (`'1' > 0` is true). The server does not change the kind of a value, but it reads a boolean as the number 0 or 1. So the two sides do not agree on two kinds, and the client refuses each comparison of two kinds before it sends a `sub`:

- a field and a literal, on each side: `eq(row.flag, 1)`, `gt(row.title, 0)`;
- two fields: `lt(row.title, row.count)`;
- two literals: `gt(true, '')`, `gte(0, 'a')`;
- a field and an item of its `inArray` list: `inArray(row.count, [1, 'two'])`.

The load of the live query fails with a `FerrobaseError`. Its code is `kind_mismatch`, and its message names the operator and the two operands, for example `the number field "count"` and `a text literal`. The client also refuses a field that the schema of the collection does not have, and a `json` field, with `unsupported_expression`. Compare a field only with a value of its own kind.

**Large numbers.** A JavaScript number at or above 2^53 is a whole number, and JSON writes it with no fraction: `4611686018427390976` goes to the server as `4611686018427391000`, and the server reads an integer. The two sides still agree:

- A `real` field compares an integer literal as the nearest double of the integer. That is the client's number again, so `eq(row.score, 4611686018427390976)` keeps the row whose `score` is that number, on both sides. In the server's evaluator and in its SQL, the rule is the same. A pair of `_on` in an `_exists` rule uses the same rule: an integer literal against a `real` field of the other collection is its nearest double. A real literal, and an integer literal against an `int` field, compare exactly.
- An `int` field holds only integers from −(2^53 − 1) to 2^53 − 1, and a `date` field holds less. A literal outside that range is above or below every value of the field on both sides, and it is never equal to one. So the client accepts the literal, and the server and TanStack DB keep the same rows.

The filter of an aggregate does not get this check. Only the server computes an aggregate, so the client has no second result that can differ.

**Known limits.** In these cases the server and TanStack DB do not agree. The live query shows the rows of TanStack DB. The server can send rows that the query does not show, or not send rows that it would show.

- `isUndefined(f)` and `isNull(f)` send the same filter (`_is_null`). On the server a field is never left out: a value is null or not null. In the client's row, a field can be absent. This occurs for a field with a read rule that the user cannot read (the server does not send its key). It also occurs for a short time when an optimistic update sets a field to `undefined`. (An optimistic insert gets null for each field that it leaves out.) TanStack DB's `isNull` is true only for null, and its `isUndefined` only for an absent value. So:
  - On a row where `f` is null, `not(isUndefined(f))` is true in TanStack DB, and the server sends no such row.
  - A field that the user cannot read: the server reads it as null. Example: `salary` has the read rule `or(eq(row.owner, user.id), isAdmin())`, and Frank does not own the row `s1`. For `isNull(row.salary)`, the server sends `s1`, and the live query does not show it. The row still counts toward the limit of the window. For `not(isNull(row.salary))`, the server does not send `s1`, but TanStack DB keeps `s1` on the rows that Frank holds.
  - For a field with a read rule, use `or(isNull(x), isUndefined(x))`, and `not(...)` of it. The client sends `{"_or": [{"x": {"_is_null": true}}, {"x": {"_is_null": true}}]}`. The server keeps a null value and a hidden value; TanStack DB keeps a null value (`isNull`) and a hidden value (`isUndefined`). Both sides keep the same rows (`isNull on a field that the user cannot read ...` in `client/tests/rules.test.ts`). A comparison on a hidden field agrees without a change: it is unknown on both sides.
- A `where` with no field, such as `lte('y', null)`, never reaches the server: TanStack DB keeps it in the live query. The subscription has no filter, so the server sends each row that the user can read, and these rows count toward the limit of 10 000 rows.
- A NaN literal is refused: the client refuses it with `unsupported_expression`, and the server refuses a tree built in code with it (`ExprError::NanLiteral`, "a number literal cannot be NaN").
- The order of two texts in `gt`, `gte`, `lt` and `lte`, also of two literals. At the first character that is not the same, when one text has a character from U+E000 to U+FFFF and the other a character above U+FFFF, the two sides do not agree. TanStack DB compares UTF-16 units, and the server compares code points (see "Ordered and limited queries").

## Ordered and limited queries

A live query can have `orderBy` and `limit`. The server serves it as a window and keeps it live:

```ts
const firstFive = useLiveQuery((q) => q.from({ note: notes }).orderBy(({ note }) => note.title).limit(5))
```

- `orderBy` takes up to 3 fields, each ascending or descending, with nulls first or last. A field of the kind `json` cannot be an order field.
- `limit` is 1 to 1000.
- A window holds every matching row from the start of the order up to the order value of its last row, ties included. TanStack DB loads the next page and repairs a window after a delete by itself. A window can hold more rows than its limit: a row that enters its range stays in it.
- Text orders by code point (the bytes of UTF-8), not by language. So `"B"` comes before `"a"` (every capital letter comes before every small letter), and `"é"` comes after `"z"`. The adapter sets the same order for TanStack DB (`stringSort: 'lexical'`). A query with a `locale` or a custom text order fails with `unsupported_order`.
- JavaScript's `<` compares UTF-16 units. That order is the same, except between a character from U+E000 to U+FFFF and a character above U+FFFF (most emoji). For example, the server puts `"｡"` (U+FF61) before `"😀"` (U+1F600), and JavaScript puts `"😀"` first. A window whose end falls between two such texts can miss a row at its end.
- A field that a field read rule hides from the user sorts as null for that user.
- A subscription with no `limit` holds at most 10 000 rows. For a larger list, use `orderBy` and `limit`.

## Reconnect

When the socket closes, the client connects again with a back-off: 250 ms, 500 ms, 1 s, 2 s, 5 s, then every 10 s, each with ±20 % random jitter. The rows stay on the screen while the client is away.

- The server gives each connection a session (`ready.session`). The client sends it back in its next `hello`. `ready.resumed` is true when the session is the same: the same data directory, the same schema, the same user and the same role.
- When `resumed` is true, the client sends for each subscription the number of the last commit that it applied. The server answers with a `delta`: the rows that changed after that number, and the ids of the rows that left. The client applies it with no flash of an empty list.
- The server sends a full snapshot in place of a delta when `resumed` is false, when the client was away longer than the tombstone retention (7 days by default), for a collection whose read rule has `exists`, and when the delta has more than 10 000 entries. A subscription with `expand` and a key subscription of related rows resume with a delta too, except a key subscription of a collection whose read rule has `exists`: it gets a snapshot, as above (see "Related rows").
- A write that the app makes while the client is away, or a write whose answer the socket lost, waits up to 60 s for the reconnect. The client then sends it again with the same write key, and the server applies it once. After 60 s the write rejects: `unknown_outcome` when the client sent it at least once, `offline` when it never sent it.

## Aggregates

An aggregate is a live count, sum, average, minimum or maximum of one collection. The server computes it in SQL and sends a small collection: one row for each group. Use it for a number that a list cannot give, such as the count of all public notes when the list holds only some of them.

This client and server speak protocol 5 (see "Sync protocol").

```ts
import { connect, ferrobaseAggregate } from '@ferrobase/client'
import { eq } from '@ferrobase/client/schema'
import { createCollection, useLiveQuery } from '@tanstack/react-db'
import schema from '../packages/notes/schema'

// A count with a filter: one row, because there is no `groupBy`.
const publicCount = createCollection(
    ferrobaseAggregate({
        connection,
        package: 'notes',
        collection: schema.notes,
        where: (note) => eq(note.private, false),
        measures: [{ fn: 'count', as: 'total' }],
    })
)
const { data } = useLiveQuery((query) => query.from({ count: publicCount }))
// data[0] is { key: '[]', total: 5 }

// A grouped count and the last title: one row for each owner.
const byOwner = createCollection(
    ferrobaseAggregate({
        connection,
        package: 'notes',
        collection: schema.notes,
        groupBy: ['owner'],
        measures: [
            { fn: 'count', as: 'notes' },
            { fn: 'max', field: 'title', as: 'last' },
        ],
    })
)
// a row: { key: '["0616C696365000000000000000"]', owner: '0616C696365000000000000000', notes: 3, last: 'c' }
```

- **Measures.** `count` (with no field: every row; with a field: the rows where it is not null), `sum` and `avg` (an `int` or `real` field), `min` and `max` (`id`, text, enum, relation, `int`, `real`, `date` or `bool`). Each measure has a name, `as`, that is unique. `count` is a number. `sum`, `avg`, `min` and `max` are `null` when no row has a value.
- **A row.** `key` is the JSON text of the group's values and is the collection's key. Then come the group fields and the measures. The types follow the schema. A group field with no `groupBy` is not there, and the result is always one row, also on an empty collection (`count` is 0).
- **`where`.** Write it with the filter builder of `@ferrobase/client/schema` (`eq`, `ne`, `lt`, `lte`, `gt`, `gte`, `and`, `or`, `not`, `inList`, `isNull`). `user` and `exists` are not allowed in it. The filter follows the same three values: a row is counted only when the filter is true for it (see "Rules and null").
- **The collection is read-only.** An insert, update or delete on it throws.

### What the server computes, and when

- The server runs the aggregate when the collection is first used, and sends the groups as `aggSnapshot`. After a commit that changes the collection (or a rule dependency of it), the aggregate is dirty. The server runs it again at most once every 250 ms and sends an `aggChange` with the groups that changed. A burst of writes costs one run at its end.
- So the count can lag a list for a moment (the list shows a new row at once, the count a quarter of a second later at most, plus the time of the query). Do not compare the two in one render.
- After a reconnect, the client asks again and gets a new snapshot. The groups change in one step: the screen does not flash.
- Aggregates have no `_version` and no resume. Each reconnect costs one query for each aggregate.

### Rules and limits

- **The read rule applies.** The server counts only the rows that the user may read. Two users can see two different counts.
- **A field with a read rule cannot be a group field or a measure field**, also for a user who may read it: the refusal must tell nothing about a hidden value. A filter may use such a field (it reads as null where it is hidden). The types refuse these fields at compile time.
- A group field is `id` or a field of kind text, enum, bool, int, date or relation. A `real` field and a `json` field cannot group rows. `sum` and `avg` of a `date` field are refused. The types cannot tell a `real` from an `int`, or a `date` from an `int`, so the server refuses these two cases with `invalid_aggregate`.
- `key` is reserved: a group field or a measure cannot be named `key`.
- An integer `sum` outside ±(2^53 − 1) is an error (`aggregate_overflow`): JavaScript cannot hold it exactly. Sums and averages of `real` fields can differ in the last bits from a sum that you compute in another order.

| Limit | Value | When it is passed |
|---|---|---|
| Measures | 8 | `invalid_aggregate` |
| Group fields | 2 | `invalid_aggregate` (a type error in TypeScript) |
| Groups | 1000 | `too_many_groups` |
| Bytes of an answer (the groups as JSON) | 1 MiB | `too_many_groups` ("the answer of the aggregate is too large") |
| Aggregates on one connection | 16 (each also counts as a subscription) | `too_many_aggregates` |

### Errors and recovery

- An error for the first request (for example `invalid_aggregate`) puts the collection in the status `error`, and `preload()` rejects with it.
- An error after the first load (`too_many_groups` or `aggregate_overflow` when a write grows the aggregate past a limit) ends the aggregate. The collection stays `ready` and keeps its last groups, which are now stale. Read the problem from `collection.health.failureReason`, as in "Sync errors".
- To start again, call `await collection.cleanup()` and then `collection.preload()`. The client sends a new request, the groups become current, and `health.failureReason` clears.
- A frame that the local store does not take after the first load makes the client ask for a fresh snapshot, once. When that fails too, the aggregate stops and the error is in `health.failureReason`.

### Cost

Each run reads every row that the user may read in the collection and that the filter keeps. The limit of 1000 groups bounds the answer, not the rows read. An aggregate over a very large collection is expensive, for each aggregate that is live and for each re-run (up to 4 a second). Use a `where` that keeps few rows, and keep few aggregates live.

## Related rows

A list of notes often shows a value from another row: the name of each note's author, or the comments of each note. The client keeps such related rows live itself. It reads the link value of each row that it holds (a note's `author`, or a note's `id` for its comments), and keeps the rows with those values live through **key subscriptions**: one subscription for each related collection and link field, "the rows whose `<field>` is one of these values". The client adds and removes values as its rows change. The server keeps no record of which rows are related. Each related row passes the read rule of its own collection for the user.

`expand` on a subscription is a **prefetch** only: the server sends the related rows of an answer's rows with that answer, so that the page shows them at once. The result is the same without it, one round trip later.

### The schema side

A path follows the relations of the schema. The example's `notes` package:

```ts
import { and, bool, collection, defineSchema, eq, relation, text, user } from '@ferrobase/client/schema'

export default defineSchema({
    authors: collection({
        fields: {
            name: text({ required: true }),
            user: relation('users', { required: true, unique: true, onDelete: 'cascade' }),
        },
        rules: { read: () => and(), create: (a) => eq(a.user, user.id), update: (a) => eq(a.user, user.id), delete: (a) => eq(a.user, user.id) },
    }),
    notes: collection({
        fields: {
            title: text({ required: true }),
            private: bool({ required: true }),
            owner: relation('users', { required: true, onDelete: 'cascade' }),
            author: relation('authors', { onDelete: 'setNull' }),
        },
        rules: { /* ... */ },
    }),
    // Only in this README: a collection that points back to notes.
    comments: collection({
        fields: {
            note: relation('notes', { required: true, onDelete: 'cascade' }),
            author: relation('authors'),
            body: text(),
        },
        // A back-relation (`comments_via_note`) reads the comments by `note`: the field needs an index.
        indexes: [{ fields: ['note'] }],
        rules: { /* ... */ },
    }),
})
```

- **A forward relation** follows a relation field: `author` on `notes` gives the author row of each note.
- **A back-relation** gives the rows that point to a row: `comments_via_note` on `notes` gives the comments whose `note` is the note. The server reads the children by the link field, so that field must be the first field of an index of the child collection (a unique index or an index of more fields counts). Without one, the path is refused with `invalid_expand`. The server makes no index for a relation field by itself.
- **A link field with a read rule cannot be expanded.** The related row would tell the hidden value. Such a path is `invalid_expand`. A related row still loses its own hidden fields.

### The client side

Make each collection that takes part with `createFerrobaseCollection`. It makes the TanStack DB collection and registers it with the connection, so that the client can put related rows into it and keep them live. Make the collections once, at module scope.

```ts
import { connect, createFerrobaseCollection } from '@ferrobase/client'
import schema from '../packages/notes/schema'

export const connection = connect({ url, userId })
export const authors = createFerrobaseCollection({ connection, package: 'notes', collection: schema.authors })
export const comments = createFerrobaseCollection({ connection, package: 'notes', collection: schema.comments })
export const notes = createFerrobaseCollection({ connection, package: 'notes', collection: schema.notes })
```

What each part does:

- **A join or an include** on a registered collection, over `id` or over a relation field that may be a key (below): TanStack DB loads the related rows with `inArray(field, values)`. The client sends this load as values of the key subscription of that collection and field, with no limit of 100 values. For `and(w, inArray(field, values))` with more than 100 values, only the values go to the server, and TanStack DB applies `w` on the client. The client checks `w` as it checks the filter of a subscription, with the same errors (`kind_mismatch`, `unsupported_expression`), so a `where` does not pass or fail by the length of its list. The rows stay live: a change, a new row, a delete, or a rule that now hides a row reaches the page. A row that points to a new value adds that value; the last row that needs a value removes it, and its rows leave the store.
- **`notes.fetchRelations('author')`**: a view of the collection. It shares the store and the writes of `notes`. The live queries that read from the view send their subscription with `expand` (the prefetch), and the client also files the link values of the rows that they hold, so the related rows are live even with no join. The types allow only the paths of the schema.
- **`alwaysFetchRelations: ['author']`** in the options of `createFerrobaseCollection`: as `fetchRelations`, for every load of the collection.
- A collection made with `createCollection(ferrobaseCollection(...))` is not registered: its loads are plain subscriptions, and an `inArray` of more than 100 values fails with `unsupported_expression`.

A field may be a key when it is `id`, or a relation field with no field read rule that is the first field of an index of its collection. Every other load is a plain subscription.

A forward relation, through a `left` join (the example app does this):

```ts
import { eq, useLiveQuery } from '@tanstack/react-db'
import { authors, notes } from '../lib/db'

const { data } = useLiveQuery((q) =>
    q
        .from({ note: notes.fetchRelations('author') })
        .join({ author: authors }, ({ note, author }) => eq(note.author, author.id), 'left')
        .orderBy(({ note }) => note.title)
        .select(({ note, author }) => ({ ...note, authorName: author?.name }))
)
// On the socket: one `sub` of notes/notes with `expand: ["author"]`, whose snapshot holds the author rows; then one
// `sub` of notes/authors with `keys: {field: "id", values: [...]}` and `since` (the values came with the prefetch), whose
// answer is a small `delta`, most often empty. The join's loads of `authors` go to that key subscription.
```

A back-relation, through an include:

```ts
import { eq, toArray, useLiveQuery } from '@tanstack/react-db'
import { comments, notes } from '../lib/db'

const { data } = useLiveQuery((q) =>
    q
        .from({ note: notes.fetchRelations('comments_via_note', 'comments_via_note.author') })
        .where(({ note }) => eq(note.id, noteId))
        .select(({ note }) => ({
            id: note.id,
            title: note.title,
            // Correlate on the parent's id: the load of the comments goes to the key subscription of comments by `note`.
            comments: toArray(q.from({ comment: comments }).where(({ comment }) => eq(comment.note, note.id))),
        }))
)
```

**Use a `left` join or an include, not an `inner` join.** TanStack DB picks which side of an `inner` join loads first by the size of the two stores when the query compiles. That side loads with no filter: a plain subscription of the whole collection (and `too_many_rows` above 10 000 rows). When the store sizes change, a row that a new membership made readable can stay missing until a reload.

### Paths

- A path is up to 3 segments joined with `.`: `author`, `comments_via_note`, `comments_via_note.author`. Each segment is read against the collection of the segment before it.
- A back-relation segment is `<child>_via_<field>`, with the SHORT name of the child collection (`comments`, not `notes/comments`). The child is in the same package as the parent. A core collection (such as `users`) has back-relations only from core collections.
- A path asks also for each of its prefixes: `comments_via_note.author` also gives `comments_via_note`. A path given twice is not an error.
- A load has at most 16 paths. A path has at most 256 bytes.

### How related rows stay live

- **Rules.** Each related row passes the read rule of its OWN collection for the user, and loses the fields that its field read rules hide. A related row that the user may not read is not sent, and nothing tells that it exists. The filter of the list does not apply to the related rows.
- **The prefetch.** A `snapshot`, a `delta`, a `keyed` and (when it can) a `change` frame carry the related rows of their rows (`expanded`). For a `change`, the server reads them only for an insert, or an update that changed a link, for at most 100 rows of one subscription in one commit, and only when a read slot is free at once: it never waits. A back-relation prefetch holds the first 1000 children of each parent by id; the key subscription then brings every child. A level of more than 10 000 rows, a related collection whose read rule has `exists`, and an `expanded` over 16 MiB are left out of the prefetch (never an error): those rows come through the key subscriptions, one round trip later.
- **Key subscriptions.** One for each related collection, link field and set of nested paths, with its values as a set. The client sends changes of the set in `keys` frames (`add` in chunks of 500 values); the server answers each `add` with `keyed`. A set larger than 10 000 values or 1 MiB of value text gets a second subscription.
- **Reconnect.** A subscription with `expand` and a key subscription resume with a `delta`, as any other subscription (see "Reconnect"). After a reconnect that is not resumed (a new server, a new schema), every subscription takes a snapshot, and each key subscription sends all its values again.
- **A failure in the client.** When the client cannot apply a frame (a store refuses a write), it reports `handler_failed`, keeps every row, asks the server again for everything, and then corrects its counts. No row leaves the store except by a server answer.

### Costs and limits

| Limit | Value | When it is passed |
|---|---|---|
| Depth of a path | 3 | `invalid_expand` |
| Paths of a load | 16 | `invalid_expand` |
| Bytes of a path | 256 | `invalid_expand` |
| Values of one key subscription (`MAX_KEY_VALUES`) | 10 000 | The client opens a second key subscription; the server refuses more with `invalid_keys` |
| Value text of one key subscription (`MAX_KEY_SET_BYTES`) | 1 MiB | As above |
| Values in one `add` of a `keys` frame (`KEY_ADD_CHUNK`, client) | 500 | The client sends more frames |
| Rows of one answer of a key subscription | 10 000 | The client splits the values of the answer, down to one value; only a value whose rows pass the limit alone gets `too_many_rows` |
| Rows of one key subscription on a dependent collection, in all its values together | 10 000 | `too_many_rows` for the values of that frame; no split |
| Values of all key subscriptions of one connection (`MAX_CONNECTION_KEY_VALUES`) | 100 000 | `invalid_keys` for the values of that frame |
| Rows with a prefetch, of one subscription in one commit (`MAX_PREFETCH_ROWS`) | 100 | The other rows' frames have no `expanded` (not an error) |
| Children of one parent in a back-relation prefetch (`MAX_BACK_RELATION_ROWS`) | 1000 | The parent is listed in `capped` (not an error) |
| Bytes of one `expanded`, and of all `expanded` of the `change` frames of one commit on one connection (`MAX_EXPANDED_BYTES`) | 16 MiB | Nodes, or later frames, have no `expanded` (not an error) |
| Rows of all subscriptions of one connection, key subscriptions included | 100 000 | `too_many_rows` |

- A key subscription is one subscription of the 100 of a connection.
- Each reconnect sends the values of each key subscription again: about 30 bytes for each value.
- The delta of a key subscription reads every row of the collection that changed after its number, and lists a changed row whose value is not in the set as a delete id (with no fields).

Limits that an app can see:

- A new related row shows one round trip after its parent when it has no prefetch: in a related collection whose read rule has `exists`, under load, and above 100 inserted rows in one commit.
- A write of the page shows at once. When it inserts a related row whose value the page does not hold live yet (for example a new author row and a note that points to it), the related row can leave the store for one round trip when the write settles before the key subscription's answer, and then comes back.
- No grace time: when the last query that needs a value unmounts, the client removes the value in the same tick. A query that mounts again more than 1 ms later (react-db's `gcTime`) shows an empty result for one round trip, as for every subscription.
- A parent with more than 10 000 readable children ends in `too_many_rows` for that value only: many values whose rows together pass the limit are split by the client into smaller answers. The related collection's `health` shows the error.
- A re-created id (an id that is deleted and then inserted again) continues its `_version`. After the tombstone retention (7 days) it starts at 1 again; a page that kept the old row in memory through a disconnection longer than that can keep the old row.

### Errors

- `invalid_expand` refuses the load (its `preload()` rejects). The causes: an unknown field or child collection; a field that is not a relation; a child field that does not point to the parent collection; a back-relation into another package, or from core into a package; a segment that names more than one relation (a name with `_via_` that can be read in two ways); a link field with a read rule; a back-relation over a field that is the first field of no index; more than 3 segments, more than 16 paths, a path over 256 bytes, or an empty path or segment. The message names the path and the segment (but not a path over 256 bytes).
- `invalid_keys`: the server refuses the field or the values of a key subscription (a value that is not a ULID, an empty `values` in a `sub`, more than 10 000 values or 1 MiB of value text, a field that may not be a key). The client does not send a value that is not a ULID: it gives the load the same error itself. The message names the field or the limit, never a value.
- An error of a key subscription shows in the `health` of the related collection, and the other values stay live. Only two codes are transient: for `storage` and `rate_limited` the client sends the values again (`storage` at most `STORAGE_RETRY_ATTEMPTS`, 5, times for one frame, each wait twice the one before; then the values are refused until the next `ready`), and the load waits (also through a closed socket: the values go again at the next `ready`). Every other code rejects the loads that wait on it: for example `invalid_keys`, `too_many_rows`, `forbidden`, `too_many_subscriptions`, `handler_failed`, `frame_too_large` (the client's own refusal of a frame of values that the server would not take), `offline` after `connection.close()`, and `unsupported_protocol` or `unknown_user` when the connection stops for good. A refused value is sent again at the next `ready`; when it is answered, a new load of it resolves. A live query whose load rejected stays in the error state; `reload()` of the live query starts it again.
- `unregistered_collection` (from the client, before anything is sent): a path goes through a collection that was not made with `createFerrobaseCollection` on this connection.
- `too_many_rows`: the limits above. The error names its cause in `FerrobaseError.limit`: `answer` (the rows of one answer; the client splits the values, so only a value too large alone is refused), `subscription` (a key subscription on a dependent collection holds at most 10 000 rows in all its values) or `connection` (the 100 000 rows of the connection). For `subscription` and `connection` a split does not help: the values of that frame are refused at once, and go again once at the next `ready`. At the first answer, the load rejects. Later (when writes grow a set past its limits), the subscription ends and the rows stay; see "Sync errors".
- A second `createFerrobaseCollection` of the same collection on one connection replaces the first, with a console warning. This keeps a module hot reload working.

## Sync protocol

The client and the server speak JSON frames on one WebSocket at `/ws`. The full protocol is in [spec 2a, section 5](docs/specs/2026-12-02-sync-2a-queries-reconnect-design.md#5-wire-protocol). Spec 2a shows `where` in the old form; [spec 2b revised, section 5](docs/specs/2026-12-04-sync-2b-keys-and-filter-spelling-design.md#5-the-format) gives the form of version 3.

The protocol version is 5. Version 3 writes each `where` in the JSON form of "Filters and rules as JSON", and has `expand` in `sub`. Version 4 adds key subscriptions (a `sub` with `keys`, the `keys` message and its `keyed` answer, [spec 2b revised, sections 8 and 9](docs/specs/2026-12-04-sync-2b-keys-and-filter-spelling-design.md#8-wire-protocol-version-4)), and a `sub` has exactly one of `where` and `keys`. In version 4 `expand` is a prefetch: `delta`, `keyed` and `change` can carry `expanded`, the frame `cap` and the field `change.path` are gone, and the client keeps related rows live (see "Related rows"). Version 5 reads each `where` with three values: a comparison with a field that is null is unknown, and `_is_null` is the only test for null (see "Rules and null"). The server refuses a `hello` with protocol 1, 2, 3 or 4: it sends `unsupported_protocol` ("this server speaks protocol 5 to 5; the client sent protocol 4") and closes the socket with 4001. Upgrade the server and the clients together.

Upgrade notes for a wrapper of a client `Connection`:

- `Connection.subscribeKeys` is now a required member. A wrapper must pass it through.
- `Connection.onReady` and `Connection.onClose` stay optional. A wrapper without them loses retry and recovery of related rows: a key set that the server ended does not subscribe again at the next `ready`, and a recovery does not end at a close. The client reports this once, with the code `incomplete_connection`.

The compiled schema has `formatVersion` 4. Format 4 reads a rule with three values for null (see "Rules and null"). A server refuses a compiled schema of an older format ("... has formatVersion 3; this server reads formatVersion 4 ..."): build the app again with the current `@ferrobase/client`. A compiled schema that names a collection, or a field of one collection, two times is also refused.

| Client to server | What it does |
|---|---|
| `hello` | Starts the connection: `protocol` (4), `userId`, and `resume` (the session of an earlier `ready`) |
| `sub` | Subscribes: `id`, `collection`, `where` (a condition, or `null`) or `keys` (`field` and `values`: the rows whose field is one of the values); for a window `orderBy` and `limit` or `until`; `since` (after a reconnect, or for values that a prefetch brought); `expand`, the paths of the related rows to prefetch |
| `keys` | Changes the set of a key subscription: `sub`, `n` (larger for each `keys`), `add` and `remove` (values), `since` (for `add`) |
| `unsub` | Ends a subscription or an aggregate |
| `agg` | Asks for a live aggregate: `id`, `collection`, `where` (a condition, or `null`), `groupBy`, `measures` |
| `write` | A batch of operations: `id`, `key` (the write key), `ops` |
| `ping` | Asks for a `pong` |

| Server to client | What it says |
|---|---|
| `ready` | `protocol`, `seq`, `schemaVersion`, `session`, `resumed`, `limits` |
| `snapshot` | The rows of a subscription at `seq`; `until` for a window with an end; for a `sub` with `expand`, `expanded` (the prefetch): for each path, its collection, its rows and (for a back-relation) the parents whose children it does not hold all (`capped`) |
| `delta` | What changed after `since`: `rows` and `deletes`; `expanded` for a `sub` with `expand` |
| `keyed` | The answer to a `keys` with `add`: `sub`, `n`, `seq`, the new `values`, their `rows`, `full`, `deletes` when it is a delta, and `expanded` |
| `change`, `commit` | A live change of a subscription (with `expanded` on an insert, or an update that changed a link, when the server computed one), and the end of each commit |
| `aggSnapshot`, `aggChange` | The groups of an aggregate at `seq`; then the groups that changed (`upserts`) and the keys that left (`deletes`) |
| `writeResult` | `ok` with `seq`, or `error` |
| `error`, `pong` | An error with a code (an error that answers a `keys` frame also has its `n`, and the key subscription stays); the answer to `ping` |

- **Write keys.** Each `write` carries a key of 16 to 64 characters (`[A-Za-z0-9_-]`); the client makes 32 random hex characters. The server stores the key with the commit, for each user, for 7 days by default. A write with a key that the server knows is not applied again: the answer is the stored one. The same key with another payload is `key_reused`.
- **Pacing.** The client sends its `sub` and `write` frames no faster than the rate that `ready.limits` tells (`ratePerSecond`, `rateBurst`), with a margin. A frame that the server still refuses with `rate_limited` is sent again after 1 s; the app gets no error.
- **Write rate.** Writes reach the server in the order that the app made them: a write that waits to be sent again holds back the later writes. An app that writes faster than 40 writes a second for 60 s gets `rate_limited` for the writes that could not be sent; a refused write whose later write the server already applied also rejects with `rate_limited`, and is not stored.

## Server code

Server code is TypeScript that runs inside the server: it checks and changes writes, it does work after a commit, and it runs jobs. The spec is `docs/specs/2026-12-06-js-runtime-3-design.md`.

### The directory and the entry

- Server code is the directory `<app>/server/`. Its entry is `<app>/server/index.ts`. An app with no entry has no server code.
- The entry can import other files and npm modules that are pure JavaScript. A module that needs a Node built-in or a native addon does not build.
- A web module must not import a file of `server/` or the module `ferrobase:server`.
- Name a collection by its client address: `notes/notes`, or `users` for a core collection.
- `ferrobase types --app <dir>` writes the types of `ferrobase:server` and the field references (see "Types of the server code"). Run it after each change of a schema.
- `ferrobase build` bundles the server code with the web build. `serve` builds it at start, or loads it from a prebuilt directory.

### The eight exports of `ferrobase:server`

`hooks` and `jobs` register code while the entry loads. A later call throws `unavailable_here`. No other export works at load.

```ts
import { hooks, reject } from 'ferrobase:server'

hooks.before('notes/notes', 'create', ({ record }) => {
    record.title = record.title.trim()
    if (!record.title) throw reject('title_required', 'A note needs a title', { field: 'title' })
})
```

`reject(code, message, { field })` refuses a write. The client gets the error `rejected`, with your `code` as its `reason` and your `field`. Any other throw gives the client `server_error` with no detail; the full error and its stack go to the log.

```ts
import { hooks, reject } from 'ferrobase:server'

hooks.guard('notes/notes', 'create', ({ user, values }) => {
    if (values.owner !== user.id) throw reject('forged_owner', 'The owner must be the sender', { field: 'owner' })
})
```

`db` reads and writes records with full authority: `db.get`, `db.find`, `db.create`, `db.update`, `db.delete`, `db.batch`, `db.transaction` and `db.sql`. Build a filter with the functions of `@ferrobase/client/filter` and the field references of `ferrobase types`.

```ts
import { eq } from '@ferrobase/client/filter'
import { db, hooks, reject } from 'ferrobase:server'
import { fields } from './ferrobase-fields.ts'

const note = fields['notes/notes']

hooks.beforeCommit('notes/notes', async ({ changes }) => {
    for (const change of changes) {
        const owner = (change.record ?? change.old)?.owner
        if (owner === undefined) continue
        const mine = await db.find('notes/notes', { where: eq(note.owner, owner), limit: 101 })
        if (mine.length > 100) throw reject('too_many_notes', 'A user can keep 100 notes', { field: 'owner' })
    }
})
```

A `db.transaction` holds the single writer, so keep it short (1 s by default). A throw rolls it back.

```ts
import { db } from 'ferrobase:server'

export async function renumber(id: string): Promise<number> {
    return db.transaction(async (tx) => {
        const [row] = await tx.sql<{ next: number }>`UPDATE notes_notes SET count = count + 1 WHERE id = ${id} RETURNING count - 1 AS next`
        await tx.update('notes/notes', id, { count: row?.next ?? 0 })
        return row?.next ?? 0
    })
}
```

`db.as(user)` has the same calls with the rules of that user: the row rules and the field rules, as for a client write. `can(user, operation, collection, record)` answers `true` or `false`. `authorize` has the same arguments and throws `rule_denied` when the answer is no. Both read the stored record, not your copy.

```ts
import { authorize, can, db, type User } from 'ferrobase:server'

export async function mayDelete(user: User, id: string): Promise<boolean> {
    const stored = await db.get('notes/notes', id)
    if (stored === null) return false
    await authorize(user, 'read', 'notes/notes', stored)
    return can(user, 'delete', 'notes/notes', stored)
}
```

`newId()` makes a ULID, as `newId` of `@ferrobase/client` does. `log` writes an event (see "The log").

```ts
import { db, log, newId } from 'ferrobase:server'

export async function addNote(owner: string): Promise<void> {
    const note = await db.as({ id: owner, role: 'member' }).create('notes/notes', { id: newId(), title: 'Milk', private: false, owner })
    log.info('notes.add', 'a note was added', { id: note.id })
}
```

### The four hook kinds

| Kind | Runs | It can |
|---|---|---|
| `guard` | Before the transaction of a write, with the values that the client sent | Refuse the write with `reject`. It has no write access to the transaction |
| `before` | In the transaction, for each record, before the write | Change the record, refuse the write, write other records |
| `beforeCommit` | In the transaction, once for the changes of one collection, after the `before` hooks | Refuse the write, write other records |
| `after` | After the commit, outside the transaction | Do slow work, write, enqueue jobs. Its errors go to the log only |

The order is fixed: the guards, then for each op the `before` hooks, then the `beforeCommit` hooks, then the commit, then the `after` hooks. Several hooks of one kind on one collection and operation run in the order of their registration, and each `before` hook sees the record as the hook before it left it. The first refusal or error stops the rest. A write that a hook makes runs the hooks again, up to a depth of 8.

### Limits and their flags

Each limit is a flag of `serve`. A value that is not valid is refused at the start, with the name of its flag.

| Limit | Default | Flag |
|---|---|---|
| Write runtimes | CPU cores less the shared threads, at least 2 | `--write-runtimes` |
| Shared threads | A quarter of the CPU cores, at least 1 | `--shared-threads` |
| Memory of one write runtime | 128 MiB | `--runtime-memory-mb` |
| Memory of the runtime of one call on a shared thread | 16 MiB | `--shared-call-memory-mb` |
| Memory of all call runtimes of one shared thread | 2 GiB | `--shared-thread-memory-mb` |
| JS of one call with no `await`, on a shared thread | 1 s | `--shared-turn-limit-ms` |
| Idle runtimes kept on a shared thread | 0 | `--shared-idle-runtimes` |
| Write runtimes that `after` hooks and jobs hold at one time | Half of the write runtimes, at least 1 | `--server-sessions` |
| `after` runs at one time | Half of the places of the shared threads | `--after-hook-concurrency` |
| Load of the bundle in one runtime | 5 s | `--runtime-load-limit-ms` |
| `before` hooks of one record | 100 ms | `--hook-limit-ms` |
| `beforeCommit` hooks of one collection | 100 ms | `--before-commit-limit-ms` |
| All hooks of one transaction, and all guards of one batch | 5 s | `--transaction-hook-limit-ms` |
| Guards of one op | 100 ms | `--guard-limit-ms` |
| An `after` hook, or one run of a job | 10 s | `--call-limit-ms` |
| One `db.transaction` | 1 s | `--transaction-limit-ms` |
| Depth of hooks that write | 8 | `--hook-depth` |
| Client writes that wait for a write runtime | 1,000 | `--runtime-queue-limit` |
| Wait of a client write for a write runtime | 5 s | `--runtime-queue-wait-ms` |
| `after` runs that wait | 10,000 | `--after-hook-backlog` |
| Jobs at one time | 4 for each shared thread | `--job-concurrency` |
| Runs of a job before it fails | 5 | `--job-attempts` |
| Delay before the second run of a job | 10 s | `--job-retry-base-ms` |
| Largest delay before a run of a job | 1 h | `--job-retry-max-ms` |
| How long a failed job is kept | 7 days | `--failed-job-retention-days` |

When a hook passes its limit, the client write gets `hook_timeout`. When a write cannot get a write runtime in time, it gets `server_busy`, and the client sends it again. The memory limit ends the call: a hook gives `server_error`, and a job run fails. Part "The memory limit of server code is not exact" says what the limit counts.

The other codes of a call in server code are `unavailable_here` (the call does not work in this place: at load, in a transaction for `fetch`, or `sql` on `db.as(user)`), `forbidden_sql` (the authorizer refused a raw statement), `unknown_job` (`jobs.enqueue` of a name that no `jobs.define` made) and `transaction_closed` (a call on a `tx` after its transaction ended).

### Jobs

```ts
import { hooks, jobs, log } from 'ferrobase:server'

jobs.define<{ noteId: string }>(
    'send-notice',
    async ({ payload, job, db }) => {
        const note = await db.get('notes/notes', payload.noteId)
        if (note === null) return
        log.info('notes.notice', 'a notice was sent', { id: note.id, attempt: job.attempt })
    },
    { attempts: 3 }
)

hooks.after('notes/notes', 'create', async ({ record }) => {
    await jobs.enqueue('send-notice', { noteId: record.id }, { delay: 60_000, key: `notice:${record.id}` })
})
```

- `jobs.enqueue(name, payload, { delay, key })` returns the id of the job. In a transaction (a `before` hook, a `beforeCommit` hook, `db.transaction`) the job exists only when the transaction commits. A second enqueue with the same name and key, while the first waits, does nothing and returns the id of the first.
- A job has a run at least one time for one enqueue. A failure, a stop of the server or the end of its thread can make it run again, so a job must be safe to run again. Each write of a run has a write key, so a run that starts again does not repeat a write that committed.
- A run that fails goes back to waiting after 10 s, then 20 s, 40 s and so on, up to `--job-retry-max-ms`. After the last attempt the job is `failed`, with its error, and stays for `--failed-job-retention-days`.
- A job has full authority and no caller. A job that acts for a user uses `db.as(user)`.

### The log

`log.debug`, `log.info`, `log.warn` and `log.error` take a context (a short, stable text), a message and an optional `extra` value. The server writes one event for each call, and a span for each guard, hook and job run, with the package (`app`), the kind, the outcome and the request id. The log goes to stderr. A thrown error has its stack mapped to your TypeScript source.

`--log-format json` writes one JSON object for each event, with the current span and the list of spans. The default, `text`, writes one line for each event. `RUST_LOG` sets the filter.

### `SIGHUP`

`kill -HUP <pid>` reloads the server code. With `--prebuilt` the server reads the directory again; without it, it builds again. It checks the new build, loads it, and then replaces the web files and the server code together. A call that runs ends on the old code. A build with another schema version is refused (the event `schema_changed`): a schema change needs a restart. The events `reload_requested`, `reloaded` and `reload_failed` tell the result.

### Authority and raw SQL

- `db` has full authority: no row rule and no field rule applies. `db.as(user)` has the authority of that user.
- Raw SQL (`db.sql`) has no rule and no validation, and a raw write runs no hook. It still feeds subscriptions. The authorizer of SQLite refuses `CREATE`, `DROP`, `ALTER`, `PRAGMA`, `ATTACH`, a write to a table whose name starts with `_`, and an update of `_seq` and `_version` (`forbidden_sql`). Raw SQL needs full authority: `db.as(user)` has no `sql`.
- Server code is trusted. It is not a sandbox against the author of the app.

### What part 3a does not have

- Routes, `fetch`, timers, a key-value store, cron and a test harness for server code (part 3b). `fetch` and the timers exist and throw `unavailable_here`.
- Registries and listeners (part 3c).
- More than one server directory. The package system comes later.
- A rebuild on a change of a file. Use `SIGHUP`.
- Delivery of the log to Sentry and to SQLite.
- `expand` and aggregates in `db.find`. Use `db.sql`.
- A graceful stop of the calls. A stop does not wait for a job or an `after` run.
- A debugger.

### Where code runs

There are two kinds of runtime. A guard and a `before` or `beforeCommit` hook of a client write run on a write runtime: it serves one write at a time, and it keeps its module state. An `after` hook and a job run on a shared thread: each call gets its own runtime, and many calls take turns on the thread. Code must give the same result on both kinds, with its module state empty.

What an app author can see differently on the two kinds:

| Subject | In a guard or a hook (write runtime) | In an `after` hook, a job (a call runtime on a shared thread) |
|---|---|---|
| Module state | Lasts between the calls of the runtime (a cache) | Empty at each call |
| Cost of a call | No load | A new runtime and one load of the bundle |
| A loop of other code | Never holds this call | Holds this call up to the turn limit |
| The memory limit | 128 MiB for the runtime; the limit of other code never ends this call | 16 MiB for this call; the limit of other code never ends this call |
| JS with no `await` | Up to the hook limits (100 ms) | Up to the turn limit (1 s), inside the call limit (10 s) |
| A record write with hooks | Runs on the same runtime, on the open transaction | Waits for a write runtime; can throw `server_busy` |
| The hooks of that write | See the module state of the caller's runtime | Never see the caller's module state |
| `db.transaction` | Not applicable (the hook is in a transaction) | Works; a loop of another call on the thread can make it time out |
| `fetch`, timers (3b) | Throw | Work outside a transaction |

### The writer and the disk

A commit does not wait for the disk (`synchronous = NORMAL` in WAL mode). A commit whose answer went out survives a crash of the server process. A power loss can lose the last commits, at most about 1,000 pages of the WAL. The database is not damaged: it has the state of an earlier commit.

After a stop that was not clean (a kill, a crash, a power loss), the next start gives the database a new id, and each client takes new snapshots of its subscriptions. A write whose answer the client got is not sent again, so a write that a lost commit held is lost. A write with no answer is sent again with its key.

A long read can keep the WAL file growing. The flag `--wal-ceiling-mb` (256 by default) sets the size at which the server stops the reads that run, with `server_busy`; the client sends them again. See "Limits and flags".

## Limits and flags

| Limit | Value | When it is passed |
|---|---|---|
| Frame from a client | 1 MiB | The server sends close 1009, then reads and drops the rest of the frame until the client closes |
| Connections in all | 10 000 (`--max-connections`) | The upgrade gets HTTP 503 |
| Connections of one user | 32 (`--max-connections-per-user`) | `error` `too_many_connections`, then close 1013 |
| Message rate of one connection | 50 a second, bursts of 200; `hello` counts | `rate_limited`; `unsub` and `ping` after `hello` are never refused |
| Subscriptions of one connection | 100 (aggregates count) | `too_many_subscriptions` |
| Rows of one snapshot | 10 000 | `too_many_rows` |
| Rows of all subscriptions of one connection | 100 000 | `too_many_rows` |
| `limit` of a window | 1000 | `invalid_order` |
| Order fields | 3 | `invalid_order` |
| An `id` of `sub`, `unsub` or `write` | 128 bytes | `invalid_message`, with no id in the answer |
| Silence | 75 s with no frame | Close 4000 (`idle`). The server pings every 30 s; a browser answers by itself, and the client sends its own `ping` after 25 s of silence |
| No `hello` | 10 s after the socket opens | Close 4000 (`no_hello`) |
| Slow client | 1024 commits that it did not read; while one of its `sub` frames waits for the server, 8192 | Close 1013 (`fell_behind`) |
| Frames while a `sub` waits | 200 frames wait in order; a `ping` gets its `pong` at once | Past 200, the server stops reading the socket until the `sub` is answered |

Close codes: 1009 frame too large; 1013 try again later (`too_many_connections` or `fell_behind`); 4000 idle or no `hello`; 4001 unsupported protocol; 4002 unknown user, or a user id that is no ULID. The client connects again after every close except 4001 and 4002.

Flags of `serve`:

- `--max-connections <n>` and `--max-connections-per-user <n>`: the connection limits above.
- `--allow-origin <origin>`: lets web pages of this origin open the socket, in addition to `localhost`, `127.0.0.1` and `[::1]` on any port. An origin is a scheme, a host and an optional port, such as `https://app.example.com`. Give it once for each origin. A request with no `Origin` header (a native app, a script) is always let in.
- `--tombstone-retention-days <n>` (7 by default, at least 1): how long the server keeps the record of a deleted row. A client that was away longer gets snapshots.
- `--write-key-retention-days <n>` (7 by default, at least 1): how long the server keeps a write key. A write sent again after this time runs again.
- `--wal-ceiling-mb <n>` (256 by default, at least 1): the ceiling of the WAL file of the database. When a long read keeps the WAL file growing above it, the server stops the reads that run, with `server_busy` (the client sends them again), and SQLite cuts the file back to the ceiling.

SIGTERM and SIGINT stop `serve` in order: the database closes, and its id stays. After any other stop (a kill, a crash, a power loss), the next start gives the database a new id, so every client takes full snapshots. A commit survives a crash of the server process; a power loss or a crash of the operating system can lose the last commits.

The server has no limit for each client address. Put that limit in the reverse proxy in front of the server.

### The memory limit of server code is not exact

The memory limit of a JS runtime (`--runtime-memory-mb`, `--shared-call-memory-mb`) counts the live bytes that QuickJS asked for. QuickJS takes small blocks from arenas of 4 KiB, and the limit does not count the arena, only the blocks in it. A script that keeps one small object in each arena can hold several times the limit in real memory. One probe held about 112 MB under a limit of 16 MiB. Set the memory limit of the process (the operating system or the container) as the outer bound. A later change can count the arenas (spec `docs/specs/2026-12-06-js-runtime-3-design.md`, section 3).

## Restore a data directory: `ferrobase data new-id`

```bash
ferrobase data new-id --data <dir>
```

Run it after you restore a data directory from a backup by hand (a copy of the files), before the server starts again. It writes a new random database id. Every session then changes, and every client takes full snapshots at its next connect.

Without it, the commit numbers of the restored database go back, and a client that reconnects can get a delta that misses changes: it keeps stale rows, and it does not learn that they are stale. The command refuses a data directory that a server holds. `--json` prints the old and the new id as one JSON document.

## Sync errors

A sync problem after the first load (for example `too_many_rows` when other users' writes take a live subscription past its limit) does not change the collection's status: it stays `ready`, and the rows stay, but nothing updates them. Read the problem from `collection.health.failureReason`; its `cause` is the `FerrobaseError`. The health of a live query shows the problems of its sources. The connection's `onProtocolError` also gets the error. The problem clears when the live query that read that subscription ends.

```ts
const message = notes.health.failureReason?.cause instanceof Error ? notes.health.failureReason.cause.message : ''
notes.on('health:change', () => {/* read health again */})
```

Do not read `collection.status` for a sync problem: it stays `ready` after the first load. The example app shows the problem in the element `sync-problem` (`example/app/index.tsx`).

## Checks

```bash
cargo test --workspace
cargo build --release -p ferrobase
./target/release/ferrobase migrate check --app example
(cd client && pnpm exec vitest run && pnpm exec tsc --noEmit)
(cd example && pnpm exec tsc --noEmit)
(cd e2e && pnpm exec playwright test)
```

Run `pnpm install --frozen-lockfile` in `client`, `example`, `e2e`, `crates/ferrobase-build/tests/fixture-uniwind` and `e2e-native/fixture` first. The client tests and the end-to-end tests need the release binary. The Rust tests need the `node_modules` of `example`, of the uniwind fixture and of the native e2e fixture.

The Rust tests of the native build also need the Hermes compiler: run `tools/build-hermesc.sh` first.

CI runs all checks on Linux x64, Linux arm64 and macOS. On macOS it also fails when the linker warns "`__eh_frame` section too large" (see `.cargo/config.toml`).

## Layout

```
Cargo.toml                    # workspace
rust-toolchain.toml
crates/
    ferrobase-data/           # expression tree, schema, database, change feed
    ferrobase-migrate/        # table shapes, canonical DDL, migration files, generator, runner, shape check
    ferrobase-js/             # QuickJS runtime: hooks and the pure schema evaluation
    ferrobase-sync/           # protocol types, subscription matching, WebSocket server
    ferrobase-build/          # web SPA build, native bundle, fingerprint, server-code bundle and schema bundle
    ferrobase/                # the binary: CLI, HTTP server, start-up
client/                       # @ferrobase/client (TypeScript)
example/                      # the example One app
    lib/db.ts                 # the notes collection and the own users row, typed from the schemas
    packages/notes/           # schema.ts, migrations/
    server/                   # index.ts (the server code), and the files of `ferrobase types`
e2e/                          # Playwright tests against the binary
e2e-native/                   # native e2e: fixture app, binary build script, runner, Maestro flows
spike/                        # the earlier spike and its answers
```

## Documents

- [Overall design](docs/specs/2026-11-30-ferrobase-design.md)
- [Thin slice design](docs/specs/2026-11-30-thin-slice-design.md)
- [Data core part 1a: schema file and migrations](docs/specs/2026-11-30-data-core-1a-schema-migrations-design.md)
- [Data core part 1b: rules](docs/specs/2026-12-01-data-core-1b-rules-design.md)
- [Build part 5a: production web build](docs/specs/2026-12-01-build-5a-web-build-design.md)
- [Sync part 2a: protocol version, ordered queries, reconnect, idempotent writes and limits](docs/specs/2026-12-02-sync-2a-queries-reconnect-design.md)
- [Sync part 2b: aggregates and expand](docs/specs/2026-12-03-sync-2b-expand-aggregates-design.md)
- [Sync part 2b revised: ids, filter spelling, key subscriptions and expand as a prefetch](docs/specs/2026-12-04-sync-2b-keys-and-filter-spelling-design.md)
- [JS runtime, jobs and logs: part 3a](docs/specs/2026-12-06-js-runtime-3-design.md)
- [Spike summary](spike/answers/SUMMARY.md)
