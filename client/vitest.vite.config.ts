import { defineConfig } from 'vitest/config'

// The tests of the vite plugin only: no server binary and no global setup (the main config runs them in CI too).
export default defineConfig({
    test: {
        include: ['tests/vite-optional.test.ts'],
    },
})
