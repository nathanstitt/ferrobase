// Entry of the QuickJS bundle: uniwind's own build code for the web, from its source (`@` is
// `node_modules/uniwind/src`). Two calls, with Rust's Tailwind and CSS steps between them (`uniwind.rs`):
// `__uniwindArtifact` (from `virtual:uniwind-artifact`), then `__uniwindVisit`.
import { visitStyleSheet } from 'lightningcss'
import { bundlerConfig } from 'virtual:uniwind-artifact'

// JSON has no NaN or infinity, and its `null` is another value to uniwind (its `removeNulls` drops it). The AST
// comes in with infinity as `1e999` (JSON.parse reads Infinity) and NaN as the string "\0NaN"; the rules go out with
// "\0NaN", "\0Infinity" and "\0-Infinity", which `uniwind/visited_json.rs` reads back. No CSS text holds U+0000.
const NAN_MARK = '\u0000NaN'
const withNaN = (_, value) => (value === NAN_MARK ? NaN : value)
const marked = (_, value) => (typeof value === 'number' && !Number.isFinite(value) ? `\u0000${value}` : value)

// uniwind's CSS visitor, which Vite's Lightning CSS step runs on Tailwind's output. The AST in as JSON;
// the new rule list out, with `$keep` references to the rules that no visitor changed.
globalThis.__uniwindVisit = (ast) => {
    const parsed = ast.includes('"\\u0000NaN"') ? JSON.parse(ast, withNaN) : JSON.parse(ast)
    return JSON.stringify(visitStyleSheet(parsed, bundlerConfig().cssVisitor, true).rules, marked)
}
