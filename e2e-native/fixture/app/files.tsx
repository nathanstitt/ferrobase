// The page of @ferrobase/client/files on a device (plan native-modules, Task 8; flows files, files-reload,
// files-save-android and files-save-ios of e2e-native/run.sh). The start link gives origin A of the test server
// (lib/files-server.py) as `files=<url>`. Each button runs one case of lib/files-cases.ts; its result shows as
// `<case>:<verdict>` (testID files-result-<case>) and goes to the log as `[fixture] files <case> <verdict> <detail>`.
// The cancel and reload steps start a download of the slow body, and the flow takes the next step after the first
// progress event (`cancel:running`, `reload:running`). Each save gets the next number: `save-<n>:<verdict>`.
import { useEffect, useRef, useState } from 'react'
import { Pressable, Text, View } from 'react-native'
import { buildNonce, log } from '../lib/app-log'
import {
    afterCancel,
    cases,
    type Info,
    loadInfo,
    type Outcome,
    reload,
    reloadCheck,
    save,
    savePrepare,
    savePrepareDocuments,
    slowDownload,
    slowStop,
} from '../lib/files-cases'

const CASES = Object.keys(cases)
const STEPS = ['cancel', 'reload', 'reload-check', 'slow-stop', 'save-prepare', 'save-prepare-documents', 'save']
const RESULTS = [...CASES, ...STEPS]

function Button({ id, label, onPress, disabled }: { id: string; label: string; onPress: () => void; disabled: boolean }) {
    return (
        <Pressable testID={id} role="button" disabled={disabled} onPress={onPress} style={{ padding: 6, backgroundColor: '#e5e7eb' }}>
            <Text style={{ fontSize: 11, color: '#111827' }}>{label}</Text>
        </Pressable>
    )
}

function Result({ name, text }: { name: string; text: string | undefined }) {
    return (
        <Text testID={`files-result-${name}`} style={{ fontSize: 10, color: '#111827' }}>
            {text ?? `${name}:none`}
        </Text>
    )
}

export default function FilesScreen() {
    const [info, setInfo] = useState<Info | null>(null)
    const [status, setStatus] = useState('files:loading')
    const [results, setResults] = useState<Record<string, string>>({})
    const abort = useRef<AbortController | null>(null)
    const saves = useRef(0)
    useEffect(() => {
        loadInfo().then(
            (loaded) => {
                setInfo(loaded)
                setStatus('files:ready')
            },
            (error: unknown) => {
                log(`files info fail ${String(error)}`)
                setStatus(`files:error ${String(error)}`)
            },
        )
    }, [])

    const show = (name: string, shown = name) => (outcome: Outcome) => {
        log(`files ${shown} ${outcome.verdict} ${outcome.detail}`)
        setResults((before) => ({ ...before, [name]: `${shown}:${outcome.verdict}` }))
    }
    const settle = (name: string, running: Promise<Outcome>, shown = name) => {
        running.then(show(name, shown), (error: unknown) => show(name, shown)({ verdict: 'fail', detail: String(error) }))
    }
    const runCase = (name: string) => () => {
        if (info) settle(name, cases[name](info))
    }
    const startCancel = () => {
        if (!info) return
        const controller = new AbortController()
        abort.current = controller
        settle('cancel', slowDownload(info, 'slow.bin', controller.signal, show('cancel')).then((end) => afterCancel(end, 'slow.bin')))
    }
    const startReload = () => {
        if (info) settle('reload', slowDownload(info, 'reload.bin', undefined, show('reload')))
    }
    const doReload = () => {
        log('files reload now')
        settle('reload', reload())
    }
    const nextSave = () => {
        saves.current += 1
        settle('save', save(`fixture-save-${buildNonce}.bin`), `save-${saves.current}`)
    }
    const off = info === null
    return (
        <View nativeID="MARKER_FILES" style={{ flex: 1, paddingTop: 96, paddingHorizontal: 8, gap: 8 }}>
            <Text testID="files-status">{status}</Text>
            <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 6 }}>
                {CASES.map((name) => (
                    <Button key={name} id={`files-run-${name}`} label={name} onPress={runCase(name)} disabled={off} />
                ))}
                {/*
                    Maestro matches text with case ignored. No label may match a text of the system save dialogs that
                    the save flows wait for or tap: Cancel, Save, Move, Browse, On My iPhone, Show roots, Downloads,
                    and the suggested name fixture-save-<nonce>.bin.
                */}
                <Button id="files-cancel-start" label="start slow download" onPress={startCancel} disabled={off} />
                <Button id="files-cancel" label="abort download" onPress={() => abort.current?.abort()} disabled={off} />
                <Button id="files-reload-start" label="reload start" onPress={startReload} disabled={off} />
                <Button id="files-reload" label="reload" onPress={doReload} disabled={off} />
                <Button id="files-reload-check" label="reload check" onPress={() => info && settle('reload-check', reloadCheck(info))} disabled={off} />
                <Button id="files-slow-stop" label="slow stop" onPress={() => info && settle('slow-stop', slowStop(info))} disabled={off} />
                <Button id="files-save-prepare" label="prepare file" onPress={() => info && settle('save-prepare', savePrepare(info))} disabled={off} />
                <Button
                    id="files-save-prepare-documents"
                    label="prepare documents file"
                    onPress={() => info && settle('save-prepare-documents', savePrepareDocuments(info))}
                    disabled={off}
                />
                <Button id="files-save" label="open dialog" onPress={nextSave} disabled={off} />
            </View>
            {RESULTS.map((name) => (
                <Result key={name} name={name} text={results[name]} />
            ))}
        </View>
    )
}
