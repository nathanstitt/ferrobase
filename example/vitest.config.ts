import { defineConfig } from 'vitest/config'

// The tests of the server code of the example (`packages/*/server/*.test.ts`). They start `ferrobase test-server`, which needs a
// release build of `ferrobase` (`cargo build --release -p ferrobase`, or `FERROBASE_BIN`).
export default defineConfig({
    test: {
        include: ['packages/*/server/**/*.test.ts'],
        testTimeout: 30_000,
        hookTimeout: 120_000,
    },
})
