// Entry of the QuickJS bundle: uniwind's own build code for the web, from its source (`@` is
// `node_modules/uniwind/src`). Two calls, with Rust's Tailwind and CSS steps between them (`uniwind.rs`).
import { buildCSS } from '@/bundler/artifacts/css'
import { UniwindBundlerConfig } from '@/bundler/config'
import { visitStyleSheet } from 'lightningcss'

let config

// What uniwind's Vite plugin does in `buildStart` (`generateArtifacts`): the `uniwind.css` artifact with
// the theme variants of the CSS entry, written to memory. The `.d.ts` file of the plugin is not made:
// it is for the editor, not the build.
globalThis.__uniwindArtifact = async (cssEntryFile, extraThemes, artifactPath) => {
    config = UniwindBundlerConfig.fromViteConfig({ cssEntryFile, extraThemes: JSON.parse(extraThemes) })
    await buildCSS(config.themes, cssEntryFile, artifactPath)
}

// uniwind's CSS visitor, which Vite's Lightning CSS step runs on Tailwind's output. The AST in as JSON;
// the new rule list out, with `$keep` references to the rules that no visitor changed.
globalThis.__uniwindVisit = (ast) => JSON.stringify(visitStyleSheet(JSON.parse(ast), config.cssVisitor, true).rules)
