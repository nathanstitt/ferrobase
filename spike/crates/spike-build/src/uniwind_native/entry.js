// Q6: entry of the QuickJS bundle for NATIVE: uniwind's own build code from its source (`@` is
// `node_modules/uniwind/src`). Two calls, with Rust's Tailwind compile between them (uniwind_native.rs).
// What uniwind's Metro transformer (`src/bundler/adapters/metro/transformer.ts`) does for the CSS entry:
//   1. `bundlerConfig.generateArtifacts(...)`: the `uniwind.css` artifact (theme variants), here to memory;
//      the `.d.ts` file is for the editor and is not made;
//   2. `compileCSS(...)` = `compileTailwind` (Rust here) + `compileNativeCSS` (uniwind's code, here).
import { buildCSS } from '@/bundler/artifacts/css'
import { UniwindBundlerConfig } from '@/bundler/config'
import { compileNativeCSS } from '@/bundler/css-compiler/compileNativeCSS'

let config

globalThis.__uniwindArtifact = async (cssEntryFile, extraThemes, artifactPath, platform) => {
    config = UniwindBundlerConfig.fromMetroConfig({ cssEntryFile, extraThemes: JSON.parse(extraThemes) }, platform)
    await buildCSS(config.themes, cssEntryFile, artifactPath)
    return config.stringifiedThemes
}

globalThis.__uniwindNative = (tailwindCSS) => compileNativeCSS(config, tailwindCSS)
