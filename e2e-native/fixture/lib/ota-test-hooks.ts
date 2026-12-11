// Test hooks of the native e2e runner's flow `ota` (e2e-native/run.sh, Task 20), from the start link. Not for a
// product app.
//   damage=1       writes the text `damaged` over the launch file of the update that runs (when it is not the
//                  embedded bundle), and logs `[fixture-ota] damaged <update id>`: the launcher must refuse that file at
//                  the next start (design 5c, section 14).
//   disconnect=1   calls disconnectUpdates() and logs `[fixture-ota] disconnected`: at the next start the launcher has
//                  no URL and must start the embedded bundle (design 5c, section 11, "A change of server").
import { disconnectUpdates } from '@ferrobase/client/updates'
import { One } from 'one'

const log = (line: string) => console.error(`[fixture-ota] ${line}`)

const join = (dir: string, name: string) => `${dir}${dir.endsWith('/') ? '' : '/'}${name}`

function param(link: string | null | undefined, name: string): string | undefined {
    const found = link?.match(new RegExp(`[?&]${name}=([^&#]*)`))
    return found ? decodeURIComponent(found[1] ?? '') : undefined
}

async function damage(): Promise<void> {
    const updates = One.Updates
    if (!updates.updateId || updates.isEmbeddedLaunch) {
        log('damage skipped: the embedded bundle runs')
        return
    }
    // The launcher keeps each update in <application support>/one-updates/<id>/ (iOS; on Android the files
    // directory, which One's file API gives as applicationSupport); main.jsbundle is the launch file.
    const dir = One.FileSystem.getDirectories().applicationSupport
    await One.FileSystem.writeFile(join(dir, `one-updates/${updates.updateId}/main.jsbundle`), 'damaged')
    log(`damaged ${updates.updateId}`)
}

export async function runTestHooks(link: string | null | undefined): Promise<void> {
    if (param(link, 'damage') === '1') await damage()
    if (param(link, 'disconnect') === '1') {
        await disconnectUpdates()
        log('disconnected')
    }
}
