import { devServerUrl } from '@ferrobase/client'

// The sync server of the fixture: the dev server that a debug bundle came from (Task 20), else the address that
// e2e-native/run.sh gives each build (a public env value, inlined).
export function serverUrl(): string {
    return devServerUrl()?.ws ?? String(process.env.FERROBASE_PUBLIC_E2E_SERVER)
}
