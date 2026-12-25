import { join } from 'node:path'
import fixture from '../playwright.fixture.config.ts'

const tsconfig = join(import.meta.dirname, 'tsconfig.json')

// The inner Playwright run of orphans.spec.ts (fixture/orphan-probe/playwright.config.ts) has its own config, so it reads
// the tsconfig from this variable; its workers and the inner run inherit it from this runner.
process.env.FERROBASE_E2E_STOCK_TSCONFIG = tsconfig

// The way back to stock Playwright, tested: the specs of `@ferrobase/playwright` (e2e/fixture/) under stock
// `@playwright/test` (this directory's own package.json), not under Flashwright (the npm alias of e2e/package.json). The
// spec files are the same files as in e2e/playwright.fixture.config.ts. Node resolves `@playwright/test` in a spec from
// the real path of the spec, which is e2e/node_modules (Flashwright); the `paths` of tsconfig.json here map it, and its
// subpaths (`@playwright/test/cli` of orphans.spec.ts), to the stock package of e2e/stock/node_modules. Playwright applies
// the `tsconfig` of the config to every file that it loads, imports and `require.resolve` too. A spec that still loaded
// Flashwright beside the stock runner would fail: Playwright refuses a `test` of a second copy of itself. The run maps
// `@playwright/test` to the ES module file (index.mjs): Node does not see the named exports of its CommonJS main. tsc
// finds no types for that file, so `tsc -p tsconfig.typecheck.json` maps it to the package directory instead; that
// check reads the fixture specs and `@ferrobase/playwright` with the types of stock Playwright.
export default {
    ...fixture,
    tsconfig,
    reporter: [['line'], ['junit', { outputFile: '.results/results-fixture-stock.xml' }]],
}
