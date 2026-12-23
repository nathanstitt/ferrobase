import { fileURLToPath } from 'node:url'

/** The output directory of the project `trace-probe`, which the project `trace-check` reads. */
export const PROBE_OUTPUT = fileURLToPath(new URL('../../test-results/trace-probe', import.meta.url))
