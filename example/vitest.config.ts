import { defineConfig } from 'vitest/config'

// The tests of the server code of the example (`packages/*/server/*.test.ts`). They start `ferrobase test-server`, which needs a
// release build of `ferrobase` (`cargo build --release -p ferrobase`, or `FERROBASE_BIN`).
export default defineConfig({
    // `@ferrobase/client` is a link to `../client`, which has its own `yjs`. A test must have one copy: a type check of
    // Yjs is `instanceof`.
    resolve: { dedupe: ['yjs'] },
    test: {
        // `y-protocols` imports `yjs` too: inlined, its import gets the same copy.
        server: { deps: { inline: ['y-protocols'] } },
        include: ['packages/*/server/**/*.test.ts'],
        testTimeout: 30_000,
        hookTimeout: 120_000,
    },
})
