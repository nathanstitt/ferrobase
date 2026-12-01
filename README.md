# Ferrobase

Ferrobase is a server framework for apps that run on web and native from one codebase. It is one Rust binary that stores data, syncs it to clients, runs server hooks, and builds and hosts the app.

## State: a thin slice

This repository holds a thin slice of the design. It has one example app that runs from end to end on macOS, Linux x64 and Linux arm64.

The slice has NO authentication. The client sends a user id and the server trusts it. The server starts only with the flag `--insecure-dev-auth`. Use it on a development machine only. Do not use it in production.

## Quick start

```bash
(cd example && pnpm install)
cargo run --release -p ferrobase -- serve --app example --data /tmp/ferrobase-data --port 4200 --insecure-dev-auth
```

Open two browser windows:

- http://127.0.0.1:4200/?user=alice
- http://127.0.0.1:4200/?user=bob

A note that Alice adds appears on Bob's page. A private note stays hidden from Bob. A hook in `example/packages/notes/server.ts` trims each title.

The server writes its log to stderr; stdout has only the JSON ready line. Set `RUST_LOG` to change the log filter, for example `RUST_LOG=debug` or `RUST_LOG=ferrobase_sync=debug`. The default is `info`.

The server binds to 127.0.0.1. The build of the web app runs inside the binary, so the running server needs no Node. One data directory serves one server at a time: a second `serve` with the same `--data` stops with an error.

## Checks

```bash
cargo test --workspace
cargo build --release -p ferrobase
(cd client && pnpm exec vitest run && pnpm exec tsc --noEmit)
(cd example && pnpm exec tsc --noEmit)
(cd e2e && pnpm exec playwright test)
```

Run `pnpm install` in `client`, `example` and `e2e` first. The client tests and the end-to-end tests need the release binary. The Rust tests of the binary need `example/node_modules`.

CI runs all checks on Linux x64, Linux arm64 and macOS. A separate CI job builds the Hermes compiler from source on Linux x64 and Linux arm64.

## Layout

```
Cargo.toml                    # workspace
rust-toolchain.toml
crates/
    ferrobase-data/           # expression tree, schema, database, migrations, change feed
    ferrobase-js/             # QuickJS runtime: hooks and the pure schema evaluation
    ferrobase-sync/           # protocol types, subscription matching, WebSocket server
    ferrobase-build/          # web SPA build, server-code bundle and schema bundle
    ferrobase/                # the binary: CLI, HTTP server, start-up
client/                       # @ferrobase/client (TypeScript)
example/                      # the example One app
    packages/notes/           # schema.ts, migrations/, server.ts
e2e/                          # Playwright tests against the binary
spike/                        # the earlier spike and its answers
```

## Documents

- [Overall design](docs/specs/2026-11-30-ferrobase-design.md)
- [Thin slice design](docs/specs/2026-11-30-thin-slice-design.md)
- [Spike summary](spike/answers/SUMMARY.md)
