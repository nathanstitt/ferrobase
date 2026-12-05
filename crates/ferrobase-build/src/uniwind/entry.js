// Entry of the QuickJS bundle: uniwind's own build code for the web, from its source (`@` is
// `node_modules/uniwind/src`). Two calls, with Rust's Tailwind and CSS steps between them (`uniwind.rs`):
// `__uniwindArtifact` (from `virtual:uniwind-artifact`), then `__uniwindVisit`.
import { visitStyleSheet } from 'lightningcss'
import { bundlerConfig } from 'virtual:uniwind-artifact'

// uniwind's CSS visitor, which Vite's Lightning CSS step runs on Tailwind's output. The AST in as JSON;
// the new rule list out, with `$keep` references to the rules that no visitor changed.
globalThis.__uniwindVisit = (ast) => JSON.stringify(visitStyleSheet(JSON.parse(ast), bundlerConfig().cssVisitor, true).rules)
