// The client's tests need Node 25 or later (spec decision 32): `node:sqlite` prints no ExperimentalWarning there.
// tests/global-setup.ts refuses an older Node with one message, so that a run does not end with one red test.

const MINIMUM = 25

/** Null for Node 25 or later; else the one message that the test set-up gives. `version` is `process.versions.node`. */
export function nodeVersionProblem(version: string): string | null {
    const major = Number(version.split('.')[0])
    return Number.isInteger(major) && major >= MINIMUM ? null : `the client needs Node ${MINIMUM} or later; this is Node ${version}`
}
