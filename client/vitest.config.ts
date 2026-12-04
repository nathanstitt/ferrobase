import { defineConfig } from 'vitest/config'

export default defineConfig({
    test: {
        include: ['tests/**/*.test.ts'],
        globalSetup: ['tests/global-setup.ts'],
        testTimeout: 30_000,
        hookTimeout: 60_000,
        fileParallelism: false,
        // The default reporter for the terminal, and every result with its full failure message in a file, so that
        // a run whose output was filtered or cut still keeps each message (client/.vitest/ is ignored by git).
        reporters: ['default', 'junit'],
        outputFile: { junit: '.vitest/results.xml' },
        // The type tests are checked by tsc (`expectTypeOf` does nothing at run time).
        typecheck: { enabled: true, include: ['tests/schema-types.test.ts', 'tests/aggregate-types.test.ts', 'tests/expand-types.test.ts'] },
    },
})
