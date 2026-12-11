// The dev lab of the native dev runner (e2e-native/spike/dev-spike.sh, mode refresh; fact N3 and the device half of
// fact N4). The runner changes DEV_LAB_TEXT_A in this file; the button dev-apply asks the scratch server for the last
// update and gives it to the dev runtime (applyJs). A hot update keeps the count; a remount logs `mounted 2`.
import { useEffect, useState } from 'react'
import { Pressable, Text, View } from 'react-native'
import { log } from '../lib/app-log'

type DevGlobal = {
    __devLabMounts?: number
    __FERROBASE_DEV__?: { origin?: string }
    __ferrobase_dev__?: {
        applyJs?: (js: { url: string; seq: number; changedIds: string[] }) => Promise<'refresh' | 'none' | 'reload'>
    }
    __ferrobase_refresh_hook?: unknown
    __REACT_DEVTOOLS_GLOBAL_HOOK__?: {
        renderers?: { size: number }
        onCommitFiberRoot?: (id: number, ...rest: unknown[]) => unknown
    }
}
const dev = globalThis as DevGlobal

type Next = { url: string; seq: number; changedIds: string[] }

function apply() {
    const origin = dev.__FERROBASE_DEV__?.origin ?? ''
    fetch(`${origin}/spike/next`)
        .then((answer) => answer.json() as Promise<Next>)
        .then((js) => {
            const applyJs = dev.__ferrobase_dev__?.applyJs
            if (applyJs === undefined) throw new Error('applyJs is not a function')
            // The runner's "no remount" window starts at this line, before the update runs (Review 7, item 5).
            log('spike-apply-start')
            return applyJs({ url: js.url, seq: js.seq, changedIds: js.changedIds })
        })
        .then(
            (result) => log(`spike-apply ${result}`),
            (error: Error) => log(`spike-apply-failed ${error.message}`),
        )
}

function Counter() {
    const [count, setCount] = useState(0)
    return (
        <Pressable testID="dev-count" role="button" onPress={() => setCount((n) => n + 1)} style={{ padding: 8, backgroundColor: '#e5e7eb' }}>
            <Text>{`count:${count}`}</Text>
        </Pressable>
    )
}

// The lines of one mount of the lab (its effect). A plain function, so that React Compiler compiles the component.
function mounted() {
    // A global count: a patch runs this module again, so a module-level count would start again at 0.
    dev.__devLabMounts = (dev.__devLabMounts ?? 0) + 1
    log(`dev-lab mounted ${dev.__devLabMounts}`)
    // Which eval the shell's `load` uses on this device (spec 9).
    log(`eval globalEvalWithSourceUrl=${typeof (globalThis as { globalEvalWithSourceUrl?: unknown }).globalEvalWithSourceUrl}`)
    const hook = dev.__REACT_DEVTOOLS_GLOBAL_HOOK__
    // `renderers` is empty when react-refresh made the hook (its own hook's `inject` keeps no renderer), so it does not
    // say if React Native's renderer uses the hook. A commit does: the next commit through the hook's
    // `onCommitFiberRoot` logs the renderer's id one time.
    log(`refresh-hook same=${String(dev.__ferrobase_refresh_hook === hook)} renderers=${String(hook?.renderers?.size)}`)
    const commit = hook?.onCommitFiberRoot
    if (hook !== undefined && commit !== undefined) {
        hook.onCommitFiberRoot = function (id, ...rest) {
            hook.onCommitFiberRoot = commit
            log(`refresh-hook commit renderer=${String(id)}`)
            return commit.call(this, id, ...rest)
        }
    }
}

export default function DevLab() {
    useEffect(mounted, [])
    return (
        <View nativeID="MARKER_DEV" style={{ flex: 1, alignItems: 'center', paddingTop: 140, gap: 16 }}>
            <Text>Dev lab</Text>
            <Counter />
            <Text testID="dev-text">DEV_LAB_TEXT_A</Text>
            <Pressable testID="dev-apply" role="button" onPress={apply} style={{ padding: 8, backgroundColor: '#e5e7eb' }}>
                <Text>Apply</Text>
            </Pressable>
        </View>
    )
}
