import { defineConfig } from 'vitest/config'

// The tests of the text keys only: no server binary and no global setup (the main config runs them in CI too).
export default defineConfig({
    test: {
        include: ['tests/text-keys.test.ts'],
    },
})
