import { defineConfig } from 'vitest/config'

export default defineConfig({
    test: {
        include: ['tests/**/*.test.ts'],
        globalSetup: ['tests/global-setup.ts'],
        testTimeout: 30_000,
        hookTimeout: 60_000,
        // Files run at the same time, one worker for each core (vitest's default): each file that needs a server starts
        // its own process on its own port (0) and its own data directory (tests/server.ts), and tests/global-setup.ts
        // makes the one app copy before any file runs; a server only reads that copy.
        // The default reporter for the terminal, and every result with its full failure message in a file, so that
        // a run whose output was filtered or cut still keeps each message (client/.vitest/ is ignored by git).
        reporters: ['default', 'junit'],
        outputFile: { junit: '.vitest/results.xml' },
        // The type tests are checked by tsc (`expectTypeOf` does nothing at run time).
        typecheck: {
            enabled: true,
            include: [
                'tests/schema-types.test.ts',
                'tests/aggregate-types.test.ts',
                'tests/expand-types.test.ts',
                'tests/search-schema-types.test.ts',
                'tests/queue-types.test.ts',
                'tests/seed-types.test.ts',
            ],
        },
    },
})
