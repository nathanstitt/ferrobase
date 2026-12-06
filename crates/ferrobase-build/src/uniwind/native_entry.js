// Entry of the QuickJS bundle for a native build: uniwind's own build code from its source (`@` is
// `node_modules/uniwind/src`). Two calls, with Rust's Tailwind compile between them (`uniwind/native.rs`):
// `__uniwindArtifact` (from `virtual:uniwind-artifact`), then `__uniwindNative`. This is what uniwind's Metro
// transformer (`src/bundler/adapters/metro/transformer.ts`) does for the CSS entry: `generateArtifacts`, then
// `compileCSS` = `compileTailwind` (Rust here) + `compileNativeCSS` (uniwind's code, here).
import { compileNativeCSS } from '@/bundler/css-compiler/compileNativeCSS'
import { bundlerConfig } from 'virtual:uniwind-artifact'

// The JavaScript source of `({ scopedVars, vars, stylesheet })` for Tailwind's CSS.
globalThis.__uniwindNative = (tailwindCSS) => compileNativeCSS(bundlerConfig(), tailwindCSS)
