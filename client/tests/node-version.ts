// The client's tests need Node 26 or later. `node:sqlite` prints no ExperimentalWarning from Node 25 (spec decision 32),
// and Node 25's undici 7 throws an uncaught `setTypeOfService EINVAL` on macOS for a socket that the peer reset (the
// server restarts of the property test); undici 8 in Node 26 guards it. tests/global-setup.ts refuses an older Node
// with one message, so that a run does not end with one red test.

const MINIMUM = 26

/** Null for Node 26 or later; else the one message that the test set-up gives. `version` is `process.versions.node`. */
export function nodeVersionProblem(version: string): string | null {
    const major = Number(version.split('.')[0])
    return Number.isInteger(major) && major >= MINIMUM ? null : `the client needs Node ${MINIMUM} or later; this is Node ${version}`
}
