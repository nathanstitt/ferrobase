// Entry of the QuickJS bundle: uniwind's own build code for the web, from its source (`@` is
// `node_modules/uniwind/src`). Two calls, with Rust's CSS steps between them (see `mod.rs`).
import { buildCSS } from '@/bundler/artifacts/css'
import { UniwindBundlerConfig } from '@/bundler/config'
import { compileTailwind } from '@/bundler/css-compiler/compileTailwind'
import { visitStyleSheet } from 'lightningcss'

let config

// What uniwind's Vite plugin does before Tailwind runs (`buildStart`: the `uniwind.css` artifact with
// the theme variants), then Tailwind's compile of the CSS entry with the classes found in the app.
globalThis.__uniwindTailwind = async (cssEntryFile, extraThemes, artifactPath) => {
    config = UniwindBundlerConfig.fromViteConfig({ cssEntryFile, extraThemes: JSON.parse(extraThemes) })
    await buildCSS(config.themes, cssEntryFile, artifactPath)
    return compileTailwind(config)
}

// uniwind's CSS visitor, which Vite's Lightning CSS step runs on Tailwind's output. The AST in as JSON; the
// new rule list out, with `$keep` references to the rules that no visitor changed.
globalThis.__uniwindVisit = (ast) => JSON.stringify(visitStyleSheet(JSON.parse(ast), config.cssVisitor, true).rules)
