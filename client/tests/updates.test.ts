// The core of the updates module (src/updates-core.ts): the steps "At start" of section 11 of the spec
// docs/specs/2026-12-07-build-5c-ota-design.md, with a fake of One's native object (tests/fake-updates.ts). No server.

import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { describe, expect, it } from 'vitest'
import {
    CHECK_GATE_MS,
    CHECK_INTERVAL_MS,
    confirmConnect,
    createUpdates,
    DEFAULT_CHANNEL,
    MAX_MESSAGE_LENGTH,
    opensScreens,
    RETRY_MS,
    parseConnectLink,
    parseRefusal,
    STATE_FILE,
    stateAfterStale,
    stateOfError,
    type Updates,
    type UpdateState,
    URL_FILE,
    UpdatesError,
    updatesUrl,
} from '../src/updates-core.ts'
import { type FakeNative, fakeUpdates, nativeError } from './fake-updates.ts'

const URL = 'https://a.example/ota/v1/production/hbc-99'

type Chunk = { text?: string; hex?: string; repeat?: number }
interface Vectors {
    refusal: { name: string; status: number; message: Chunk[] | null }[]
    updatesUrl: { name: string; fileHex: string | null; buildTime: string | null; url: string | null }[]
}

const vectors: Vectors = JSON.parse(
    readFileSync(resolve(import.meta.dirname, '../../crates/ferrobase-build/tests/fixture-ota/ota-vectors.json'), 'utf8')
)

function joined(chunks: Chunk[]): string {
    return chunks.map((c) => (c.text ?? Buffer.from(c.hex ?? '', 'hex').toString('utf8')).repeat(c.repeat ?? 1)).join('')
}

const json426 = vectors.refusal.find((v) => v.name === 'json-426')
if (!json426?.message) throw new Error('ota-vectors.json has no refusal vector json-426')
const MESSAGE_426 = joined(json426.message)

/** The launcher's parser of an update URL (`isUpdatesURL` of the patch, change 1), as a test oracle. */
function launcherAccepts(text: string): boolean {
    let index: number
    if (text.startsWith('https://')) index = 8
    else if (text.startsWith('http://')) index = 7
    else return false
    const alnum = (c: string) => /^[A-Za-z0-9]$/.test(c)
    const hostStart = index
    if (text[index] === '[') {
        index += 1
        while (index < text.length && text[index] !== ']') {
            if (!/^[0-9a-fA-F:.]$/.test(text[index] ?? '')) return false
            index += 1
        }
        if (index >= text.length || index - hostStart <= 1) return false
        index += 1
    } else {
        while (index < text.length && (alnum(text[index] ?? '') || text[index] === '.' || text[index] === '-')) index += 1
        if (index === hostStart) return false
    }
    if (text[index] === ':') {
        index += 1
        let port = 0
        let digits = 0
        while (index < text.length && /^[0-9]$/.test(text[index] ?? '')) {
            port = port * 10 + Number(text[index])
            digits += 1
            index += 1
            if (digits > 5) return false
        }
        if (digits === 0 || port < 1 || port > 65_535) return false
    }
    if (index !== text.length && text[index] !== '/') return false
    for (; index < text.length; index += 1) {
        const c = text[index] ?? ''
        if (!(alnum(c) || "-._~!$&'()*+,;=:@%/".includes(c))) return false
    }
    return true
}

const stateText = (url: string, updateId: string, reloadedFor: string | null) => JSON.stringify({ url, updateId, reloadedFor })

function storedState(files: Map<string, string>): { url?: string; updateId?: string; reloadedFor?: string | null } {
    return JSON.parse(files.get(STATE_FILE) ?? '{}')
}

const available = (id: string) => ({ type: 'available' as const, manifest: { id } })
const fetched = (id: string) => ({ type: 'fetched' as const, manifest: { id } })

describe('the constants', () => {
    it('have the values of section 15', () => {
        expect([CHECK_GATE_MS, CHECK_INTERVAL_MS, URL_FILE, STATE_FILE, DEFAULT_CHANNEL]).toEqual([
            3000,
            900_000,
            'ferrobase-updates-url',
            'ferrobase-updates-state',
            'production',
        ])
    })
})

describe('checkUpdates at start', () => {
    it('web_or_a_debug_binary_is_disabled', async () => {
        const fake = fakeUpdates({ isEnabled: false, files: { [URL_FILE]: URL } })
        expect(await createUpdates(fake.deps).checkUpdates()).toEqual({ status: 'disabled' })
        expect(fake.calls).toEqual([])
    })

    it('no_url_file_is_no_server', async () => {
        const fake = fakeUpdates()
        expect(await createUpdates(fake.deps).checkUpdates()).toEqual({ status: 'no-server' })
        expect(fake.calls).toEqual([])
        expect(fake.lines).toContain('url none')
    })

    it('an_empty_url_file_is_no_server', async () => {
        for (const text of ['', ' \n']) {
            const fake = fakeUpdates({ files: { [URL_FILE]: text } })
            expect(await createUpdates(fake.deps).checkUpdates()).toEqual({ status: 'no-server' })
            expect(fake.calls).toEqual([])
        }
    })

    it('none_is_current_and_stores_the_pair', async () => {
        const fake = fakeUpdates({ updateId: 'u1', files: { [URL_FILE]: URL } })
        fake.native.script.check = [{ type: 'none' }]
        expect(await createUpdates(fake.deps).checkUpdates()).toEqual({ status: 'current', updateId: 'u1' })
        expect(JSON.parse(fake.files.get(STATE_FILE) ?? '')).toEqual({ url: URL, updateId: 'u1', reloadedFor: null, reloadedFrom: null })
        expect(fake.calls).toEqual(['check'])
        expect(fake.lines).toEqual([`url ${URL}`, 'check none', 'state current updateId=u1'])
    })

    it('available_fetches_and_reloads', async () => {
        const fake = fakeUpdates({ files: { [URL_FILE]: URL } })
        fake.native.script.check = [available('n1')]
        fake.native.script.fetch = [fetched('n1')]
        await createUpdates(fake.deps).checkUpdates()
        expect(fake.calls).toEqual(['check', 'fetch', 'reload'])
        expect(storedState(fake.files).reloadedFor).toBe('n1')
        expect(fake.lines).toContain('check available id=n1')
        expect(fake.lines).toContain('fetch fetched id=n1')
        expect(fake.lines).toContain('reload')
    })

    it('a_reload_that_does_not_change_the_running_update_is_not_done_again', async () => {
        const fake = fakeUpdates({ updateId: 'old', files: { [URL_FILE]: URL, [STATE_FILE]: stateText(URL, 'old', 'x') } })
        fake.native.script.check = [available('x')]
        const updates = createUpdates(fake.deps)
        expect(await updates.checkUpdates()).toEqual({ status: 'offline', code: 'E_UPDATES_NOT_APPLIED', usable: false })
        expect(fake.calls).toEqual(['check'])
        // A later update with another id clears the guard, but this start reloaded already: no second reload.
        fake.native.script.check = [available('y')]
        expect(await updates.checkUpdates()).toEqual({ status: 'offline', code: 'E_UPDATES_NOT_APPLIED', usable: false })
        expect(fake.calls).toEqual(['check', 'check'])
        expect(storedState(fake.files).reloadedFor).toBeNull()
        // The next start fetches and reloads it.
        const next = fakeUpdates({ updateId: 'old', files: Object.fromEntries(fake.files) })
        next.native.script.check = [available('y')]
        next.native.script.fetch = [fetched('y')]
        await createUpdates(next.deps).checkUpdates()
        expect(next.calls).toEqual(['check', 'fetch', 'reload'])
        expect(storedState(next.files).reloadedFor).toBe('y')
    })

    it('a_reload_for_another_url_is_no_guard', async () => {
        const other = 'https://b.example/ota/v1/production/hbc-99'
        const fake = fakeUpdates({ files: { [URL_FILE]: URL, [STATE_FILE]: stateText(other, 'old', 'x') } })
        fake.native.script.check = [available('x')]
        fake.native.script.fetch = [fetched('x')]
        await createUpdates(fake.deps).checkUpdates()
        expect(fake.calls).toEqual(['check', 'fetch', 'reload'])
    })

    it('a_426_is_update_app_with_the_servers_message', async () => {
        const fake = fakeUpdates({ files: { [URL_FILE]: URL } })
        fake.native.script.check = [nativeError('E_UPDATES_REFUSED', MESSAGE_426)]
        const state = await createUpdates(fake.deps).checkUpdates()
        expect(state).toEqual({
            status: 'refused',
            reason: 'update_app',
            message:
                'This version of the app does not fit this server. Install the current version of the app. If the app is current, the server needs an upgrade.',
            httpStatus: 426,
        })
        expect(opensScreens(state)).toBe(false)
        expect(fake.lines).toContain(`error code=E_UPDATES_REFUSED message=${MESSAGE_426}`)
    })

    it('a_404_is_no_update', async () => {
        const body = JSON.stringify({ error: 'no_update', message: 'This server has no app for this device.' })
        const fake = fakeUpdates({ files: { [URL_FILE]: URL } })
        fake.native.script.check = [nativeError('E_UPDATES_REFUSED', JSON.stringify({ status: 404, body }))]
        expect(await createUpdates(fake.deps).checkUpdates()).toEqual({
            status: 'refused',
            reason: 'no_update',
            message: 'This server has no app for this device.',
            httpStatus: 404,
        })
    })

    it('a_400_is_server_error', async () => {
        const body = JSON.stringify({ error: 'invalid_request', message: 'The channel is not valid.' })
        const fake = fakeUpdates({ files: { [URL_FILE]: URL } })
        fake.native.script.check = [nativeError('E_UPDATES_REFUSED', JSON.stringify({ status: 400, body }))]
        expect(await createUpdates(fake.deps).checkUpdates()).toEqual({
            status: 'refused',
            reason: 'server_error',
            message: 'The channel is not valid.',
            httpStatus: 400,
        })
    })

    it('a_proxy_answer_keeps_a_usable_app_open', async () => {
        const proxy = [
            { status: 502, body: '<html><body>Bad Gateway</body></html>' },
            { status: 404, body: '<html>Not Found</html>' },
            { status: 426, body: '' },
            { status: 426, body: JSON.stringify({ error: 'no_update', message: 'the word of another status' }) },
            { status: 503, body: JSON.stringify({ error: 'ota_unavailable', message: 'The store does not load.' }) },
        ]
        for (const answer of proxy) {
            const message = JSON.stringify(answer)
            // The pair is stored: the app keeps its screens.
            const paired = fakeUpdates({ updateId: 'u1', files: { [URL_FILE]: URL, [STATE_FILE]: stateText(URL, 'u1', null) } })
            paired.native.script.check = [nativeError('E_UPDATES_REFUSED', message)]
            const state = await createUpdates(paired.deps).checkUpdates()
            expect(state, message).toEqual({ status: 'offline', code: 'E_UPDATES_REFUSED', usable: true })
            expect(opensScreens(state)).toBe(true)
            // No pair: not usable.
            const unpaired = fakeUpdates({ updateId: 'u1', files: { [URL_FILE]: URL } })
            unpaired.native.script.check = [nativeError('E_UPDATES_REFUSED', message)]
            expect(await createUpdates(unpaired.deps).checkUpdates(), message).toEqual({
                status: 'offline',
                code: 'E_UPDATES_REFUSED',
                usable: false,
            })
        }
    })

    it('a_refusal_message_that_is_not_json_is_offline', async () => {
        for (const message of ['Bad Gateway', '{"status":"502","body":""}', '{"status":502}', '[]', '']) {
            const fake = fakeUpdates({ files: { [URL_FILE]: URL } })
            fake.native.script.check = [nativeError('E_UPDATES_REFUSED', message)]
            expect(await createUpdates(fake.deps).checkUpdates(), message).toEqual({
                status: 'offline',
                code: 'E_UPDATES_REFUSED',
                usable: false,
            })
        }
    })

    it('each_refusal_vector_of_the_launcher_parses', () => {
        const withMessage = vectors.refusal.filter((v) => v.message !== null)
        // The brief of Task 17 says 5: the vectors file of Task 1's fix rounds has 8 (11 vectors, 3 with no message).
        expect(withMessage).toHaveLength(8)
        for (const vector of withMessage) {
            const parsed = parseRefusal(joined(vector.message ?? []))
            expect(parsed?.status, vector.name).toBe(vector.status)
            expect(typeof parsed?.body, vector.name).toBe('string')
        }
        expect(parseRefusal(MESSAGE_426)?.body).toContain('"error":"update_app"')
    })

    it('a_bad_update_is_refused_and_logged', async () => {
        const id = 'eeedd242e89ac6f7db121b6cdb17ae73'
        const message = JSON.stringify({ id, reason: 'Error: fixture: throw before the root layout' })
        const fake = fakeUpdates({ files: { [URL_FILE]: URL, [STATE_FILE]: stateText(URL, 'u1', id) } })
        fake.native.script.check = [nativeError('E_UPDATES_BAD_UPDATE', message)]
        const state = await createUpdates(fake.deps).checkUpdates()
        expect(state).toEqual({ status: 'refused', reason: 'bad_update', message: 'This update failed on this device.' })
        expect(opensScreens(state)).toBe(false)
        expect(fake.lines).toContain(`bad update id=${id} reason=Error: fixture: throw before the root layout`)
        expect(storedState(fake.files)).toEqual({ url: URL, updateId: 'u1', reloadedFor: null, reloadedFrom: null })
    })

    // Final review, S1: the launcher drops the staged update of a reload at its select (a hash that fails on the device,
    // another runtime version) and refuses it, so each later check gives E_UPDATES_BAD_UPDATE for that id. The guard
    // takes the refusal, and the state follows the pair rule: the bundle that runs was current with this server, so the
    // app opens its screens. No start reloads again, and no error screen stays.
    it('a_staged_update_that_the_launcher_drops_follows_the_pair_rule', async () => {
        const fake = fakeUpdates({ updateId: 'A', files: { [URL_FILE]: URL } })
        fake.native.script.check = [{ type: 'none' }]
        expect(await createUpdates(fake.deps).checkUpdates()).toEqual({ status: 'current', updateId: 'A' })
        fake.native.script.check = [available('X')]
        fake.native.script.fetch = [fetched('X')]
        await createUpdates(fake.deps).checkUpdates()
        expect(storedState(fake.files)).toMatchObject({ url: URL, updateId: 'A', reloadedFor: 'X' })
        // The reload gives a start that still runs A: the launcher refused X at its select.
        const bad = nativeError('E_UPDATES_BAD_UPDATE', JSON.stringify({ id: 'X', reason: 'the files of the update on the device do not have their hashes' }))
        for (let start = 0; start < 3; start += 1) {
            fake.native.script.check = [bad]
            const state = await createUpdates(fake.deps).checkUpdates()
            expect(state).toEqual({ status: 'offline', code: 'E_UPDATES_BAD_UPDATE', usable: true })
            expect(opensScreens(state)).toBe(true)
        }
        expect(fake.calls.filter((call) => call === 'reload')).toHaveLength(1)
        expect(storedState(fake.files)).toEqual({ url: URL, updateId: 'A', reloadedFor: null, reloadedFrom: null })
    })

    it('a_bad_update_is_tried_again_when_the_launcher_lets_it', async () => {
        const fake = fakeUpdates({ files: { [URL_FILE]: URL, [STATE_FILE]: stateText(URL, 'u1', 'x') } })
        const updates = createUpdates(fake.deps)
        fake.native.script.check = [nativeError('E_UPDATES_BAD_UPDATE', JSON.stringify({ id: 'x', reason: 'r' }))]
        await updates.checkUpdates()
        // After its 24 hours the launcher lets the update through one time again.
        fake.native.script.check = [available('x')]
        fake.native.script.fetch = [fetched('x')]
        await updates.checkUpdates()
        expect(fake.calls).toEqual(['check', 'check', 'fetch', 'reload'])
    })

    it('another_error_is_offline_with_its_code', async () => {
        const cases: [Error, string][] = [
            [nativeError('E_UPDATES_CHECK', 'the request failed'), 'E_UPDATES_CHECK'],
            [nativeError(undefined, 'no code'), 'E_UPDATES_UNKNOWN'],
        ]
        for (const [error, code] of cases) {
            const fake = fakeUpdates({ files: { [URL_FILE]: URL } })
            fake.native.script.check = [error]
            expect(await createUpdates(fake.deps).checkUpdates()).toEqual({ status: 'offline', code, usable: false })
            expect(fake.lines).toContain(`error code=${code} message=${error.message}`)
        }
        const fake = fakeUpdates({ files: { [URL_FILE]: URL } })
        fake.native.script.check = [available('n')]
        fake.native.script.fetch = [nativeError('E_UPDATES_FETCH', 'a hash failed')]
        expect(await createUpdates(fake.deps).checkUpdates()).toEqual({ status: 'offline', code: 'E_UPDATES_FETCH', usable: false })
        expect(fake.calls).toEqual(['check', 'fetch'])
        expect(storedState(fake.files).reloadedFor ?? null).toBe(null)
    })

    it('usable_needs_the_stored_pair', async () => {
        const other = 'https://b.example/ota/v1/production/hbc-99'
        const cases: [string, string, boolean][] = [
            [URL, 'another', false],
            [other, 'u1', false],
            [URL, 'u1', true],
        ]
        for (const [url, updateId, usable] of cases) {
            const fake = fakeUpdates({ updateId: 'u1', files: { [URL_FILE]: URL, [STATE_FILE]: stateText(url, updateId, null) } })
            fake.native.script.check = [nativeError('E_UPDATES_CHECK', 'offline')]
            expect(await createUpdates(fake.deps).checkUpdates()).toEqual({ status: 'offline', code: 'E_UPDATES_CHECK', usable })
        }
        // A state file that does not read holds no pair.
        const fake = fakeUpdates({ updateId: 'u1', files: { [URL_FILE]: URL, [STATE_FILE]: '{' } })
        fake.native.script.check = [nativeError('E_UPDATES_CHECK', 'offline')]
        expect(await createUpdates(fake.deps).checkUpdates()).toEqual({ status: 'offline', code: 'E_UPDATES_CHECK', usable: false })
    })

    // Ruling after Task 18, review 17 probe P19: the state file is read into objects with no prototype, so a key of
    // Object.prototype, or a `__proto__` key in the file, gives no pair.
    it('the_state_file_gives_no_value_through_a_prototype', async () => {
        const proto = Object.prototype as Record<string, unknown>
        proto.url = URL
        proto.updateId = 'u1'
        try {
            for (const text of ['{}', `{"__proto__":{"url":"${URL}","updateId":"u1"}}`]) {
                const fake = fakeUpdates({ updateId: 'u1', files: { [URL_FILE]: URL, [STATE_FILE]: text } })
                fake.native.script.check = [nativeError('E_UPDATES_CHECK', 'offline')]
                expect(await createUpdates(fake.deps).checkUpdates(), text).toEqual({ status: 'offline', code: 'E_UPDATES_CHECK', usable: false })
            }
        } finally {
            delete proto.url
            delete proto.updateId
        }
        const own = fakeUpdates({ updateId: 'u1', files: { [URL_FILE]: URL, [STATE_FILE]: `{"__proto__":{"x":1},"url":"${URL}","updateId":"u1"}` } })
        own.native.script.check = [nativeError('E_UPDATES_CHECK', 'offline')]
        expect(await createUpdates(own.deps).checkUpdates()).toEqual({ status: 'offline', code: 'E_UPDATES_CHECK', usable: true })
    })

    // Ruling after Task 18, review 17 probe P19: the message of a refusal is capped where the module shows or logs it.
    it('a_long_refusal_message_is_capped', async () => {
        const long = JSON.stringify({ status: 426, body: JSON.stringify({ error: 'update_app', message: 'm'.repeat(5_000_000) }) })
        const fake = fakeUpdates({ files: { [URL_FILE]: URL } })
        fake.native.script.check = [nativeError('E_UPDATES_REFUSED', long)]
        const state = await createUpdates(fake.deps).checkUpdates()
        expect(state).toMatchObject({ status: 'refused', reason: 'update_app', httpStatus: 426 })
        expect((state as { message: string }).message).toBe('m'.repeat(MAX_MESSAGE_LENGTH))
        expect(fake.lines.length).toBeGreaterThan(0)
        for (const line of fake.lines) expect(line.length).toBeLessThanOrEqual(MAX_MESSAGE_LENGTH + 100)
        // A short message stays whole.
        expect(stateOfError(nativeError('E_UPDATES_REFUSED', MESSAGE_426), false)).toMatchObject({ status: 'refused' })
        expect(MAX_MESSAGE_LENGTH).toBe(1024)
    })

    it('state_of_error_is_the_rule_of_each_rejection', () => {
        expect(stateOfError(nativeError('E_UPDATES_CHECK', 'x'), true)).toEqual({ status: 'offline', code: 'E_UPDATES_CHECK', usable: true })
        expect(stateOfError('a text', false)).toEqual({ status: 'offline', code: 'E_UPDATES_UNKNOWN', usable: false })
        expect(stateOfError(nativeError('E_UPDATES_REFUSED', MESSAGE_426), true)).toMatchObject({ status: 'refused', reason: 'update_app' })
    })

    it('opens_screens_only_for_current_and_usable_offline', () => {
        const states: [UpdateState, boolean][] = [
            [{ status: 'disabled' }, false],
            [{ status: 'no-server' }, false],
            [{ status: 'current', updateId: 'u' }, true],
            [{ status: 'staged', updateId: 'u' }, false],
            [{ status: 'offline', code: 'E_UPDATES_CHECK', usable: true }, true],
            [{ status: 'offline', code: 'E_UPDATES_CHECK', usable: false }, false],
            [{ status: 'refused', reason: 'update_app', message: 'm', httpStatus: 426 }, false],
        ]
        for (const [state, opens] of states) expect(opensScreens(state), JSON.stringify(state)).toBe(opens)
    })

    it('two_checks_at_one_time_are_one_check', async () => {
        const fake = fakeUpdates({ files: { [URL_FILE]: URL } })
        fake.native.script.check = [{ type: 'none' }]
        const updates = createUpdates(fake.deps)
        const first = updates.checkUpdates()
        const second = updates.checkUpdates()
        expect(second).toBe(first)
        expect(await second).toEqual({ status: 'current', updateId: 'running-id' })
        expect(fake.calls).toEqual(['check'])
    })
})

describe('connectUpdates and disconnectUpdates', () => {
    it('connect_writes_the_url_and_checks', async () => {
        const fake = fakeUpdates({ bytecodeVersion: 99 })
        fake.native.script.check = [{ type: 'none' }]
        const state = await createUpdates(fake.deps).connectUpdates({ server: 'https://a.example', channel: 'staging' })
        expect(fake.files.get(URL_FILE)).toBe('https://a.example/ota/v1/staging/hbc-99')
        expect(state).toEqual({ status: 'current', updateId: 'running-id' })
        expect(fake.calls).toEqual(['check'])
    })

    it('the_default_channel_is_production', async () => {
        const fake = fakeUpdates()
        fake.native.script.check = [{ type: 'none' }]
        await createUpdates(fake.deps).connectUpdates({ server: 'https://a.example' })
        expect(fake.files.get(URL_FILE)).toBe('https://a.example/ota/v1/production/hbc-99')
    })

    it('a_path_prefix_stays', async () => {
        const fake = fakeUpdates()
        fake.native.script.check = [{ type: 'none' }]
        await createUpdates(fake.deps).connectUpdates({ server: 'https://a.example/apps/one/' })
        expect(fake.files.get(URL_FILE)).toBe('https://a.example/apps/one/ota/v1/production/hbc-99')
    })

    it('connect_refuses_http_to_a_public_host_before_a_request', async () => {
        const fake = fakeUpdates()
        const updates = createUpdates(fake.deps)
        const error = await updates.connectUpdates({ server: 'http://a.example' }).catch((e: unknown) => e)
        expect(error).toBeInstanceOf(UpdatesError)
        expect((error as UpdatesError).code).toBe('invalid_server_url')
        expect(fake.calls).toEqual([])
        expect(fake.files.size).toBe(0)
    })

    it('http_is_allowed_for_local_hosts', () => {
        const local = [
            ['http://localhost:8080', 'http://localhost:8080'],
            ['http://box.local', 'http://box.local'],
            ['http://10.0.2.2:8080', 'http://10.0.2.2:8080'],
            ['http://192.168.1.5', 'http://192.168.1.5'],
            ['http://172.31.0.1', 'http://172.31.0.1'],
            ['http://169.254.1.1', 'http://169.254.1.1'],
            ['http://127.0.0.1:3000', 'http://127.0.0.1:3000'],
            ['http://[::1]:8080', 'http://[::1]:8080'],
            ['http://[fd00::1]', 'http://[fd00::1]'],
            ['http://[fe80::1]', 'http://[fe80::1]'],
        ]
        for (const [server, base] of local) {
            const url = updatesUrl(server ?? '', 'production', 99)
            expect(url).toBe(`${base}/ota/v1/production/hbc-99`)
            expect(launcherAccepts(url), url).toBe(true)
        }
    })

    it('http_is_refused_for_172_32_and_for_11', () => {
        for (const server of ['http://172.32.0.1', 'http://11.0.0.1', 'http://172.15.0.1', 'http://[2001:db8::1]', 'http://[fec0::1]']) {
            expect(() => updatesUrl(server, 'production', 99), server).toThrow(UpdatesError)
        }
        // Over https each host is allowed.
        expect(updatesUrl('https://11.0.0.1', 'production', 99)).toBe('https://11.0.0.1/ota/v1/production/hbc-99')
    })

    it('a_url_with_a_query_is_refused', () => {
        for (const server of ['https://a.example/?x=1', 'https://a.example/#top', 'https://a.example?']) {
            expect(() => updatesUrl(server, 'production', 99), server).toThrow(UpdatesError)
        }
    })

    it('a_bad_channel_is_refused', () => {
        for (const channel of ['Prod', '', 'a'.repeat(33), '1prod', 'pro_d']) {
            const error = (() => {
                try {
                    updatesUrl('https://a.example', channel, 99)
                } catch (e) {
                    return e
                }
            })()
            expect(error, channel).toBeInstanceOf(UpdatesError)
            expect((error as UpdatesError).code).toBe('invalid_channel')
        }
        expect(updatesUrl('https://a.example', `a${'-'.repeat(31)}`, 99)).toContain('/ota/v1/a-')
    })

    it('the_scheme_and_the_host_are_written_in_lower_case', () => {
        expect(updatesUrl('HTTPS://A.Example/Path', 'production', 99)).toBe('https://a.example/Path/ota/v1/production/hbc-99')
    })

    it('each_url_that_the_launcher_refuses_is_refused_or_written_in_its_accepted_form', () => {
        let refused = 0
        for (const vector of vectors.updatesUrl) {
            const text = vector.fileHex === null ? vector.buildTime : Buffer.from(vector.fileHex, 'hex').toString('utf8')
            if (text === null) continue
            let url: string | undefined
            try {
                url = updatesUrl(text, 'production', 99)
            } catch (error) {
                expect(error, vector.name).toBeInstanceOf(UpdatesError)
                refused += 1
                continue
            }
            expect(launcherAccepts(url), `${vector.name}: ${url}`).toBe(true)
            // A URL that the launcher refuses is written only in another form (the scheme in lower case).
            if (vector.url === null && vector.fileHex !== null) expect(vector.name).toBe('upper-scheme')
        }
        expect(refused).toBeGreaterThan(10)
    })

    // Ruling after Task 18, review 17 probe P21: each edge of a server URL is refused, or written in one form.
    it('each_edge_of_a_server_url_is_refused_or_written_in_one_form', () => {
        const refused = [
            'https://a.example/%zz',
            'https://a.example/%4',
            'https://a.example/../x',
            'https://a.example/./x',
            'https://a.example/a/..',
            'https://a.example//x',
            'http://-.local',
            'http://a-.local',
            'http://a..local',
            'https://a..b',
            'https://.',
            'https://a.example.',
            `https://${'a'.repeat(64)}.example`,
            'https://1.2.3',
            'https://256.1.1.1',
            'https://01.2.3.4',
            'https://0x7f.0.0.1',
            'http://[::ffff:127.0.0.1]',
            'http://[fe80::1%25en0]',
            'https://a.example:0',
            'http://127.0.0.1.',
            'https://a.example\\@b',
            'https://a.example/ota/v1/x',
            'https://a.example/ota/v1',
            'https://a.example/p/ota/v1/',
            // Review 19, item 5: the Kelvin sign (U+212A) is `k` after toLowerCase(); the host is tested for ASCII first.
            'https://Kelvin.example',
            'https://a.K',
        ]
        for (const server of refused) {
            expect(() => updatesUrl(server, 'production', 99), server).toThrow(UpdatesError)
        }
        const written = [
            ['https://a.example:080', 'https://a.example:80'],
            ['HTTPS://A.EXAMPLE/P', 'https://a.example/P'],
            ['http://a.local', 'http://a.local'],
            ['https://a-b.example/ota', 'https://a-b.example/ota'],
            [`https://${'a'.repeat(63)}.example`, `https://${'a'.repeat(63)}.example`],
            ['https://a.example/%41', 'https://a.example/%41'],
        ]
        for (const [server, base] of written) {
            const url = updatesUrl(server ?? '', 'production', 99)
            expect(url, server).toBe(`${base}/ota/v1/production/hbc-99`)
            expect(launcherAccepts(url), url).toBe(true)
        }
    })

    it('disconnect_gives_no_server', async () => {
        const fake = fakeUpdates({ files: { [URL_FILE]: URL, [STATE_FILE]: stateText(URL, 'u1', null) } })
        const updates = createUpdates(fake.deps)
        await updates.disconnectUpdates()
        expect(fake.files.get(URL_FILE)).toBe('')
        expect(fake.files.get(STATE_FILE)).toBe('')
        expect(await updates.checkUpdates()).toEqual({ status: 'no-server' })
        expect(fake.calls).toEqual([])
    })
})

/** A promise of the first state that `updates` gives to a listener with the status `status`. */
function nextState(updates: Updates, status: UpdateState['status']): Promise<UpdateState> {
    return new Promise((resolve) => {
        const stop = updates.subscribe((state) => {
            if (state.status !== status) return
            stop()
            resolve(state)
        })
    })
}

/** A step of `check` that the test ends: the promise, and the function that resolves it. */
function held<T>(): { promise: Promise<T>; resolve: (value: T) => void } {
    let resolve: (value: T) => void = () => {}
    const promise = new Promise<T>((r) => {
        resolve = r
    })
    return { promise, resolve }
}

describe('the start gate', () => {
    it('the_gate_gives_the_check_when_it_ends_first', async () => {
        const fake = fakeUpdates({ updateId: 'u1', files: { [URL_FILE]: URL } })
        fake.native.script.check = [{ type: 'none' }]
        const updates = createUpdates(fake.deps)
        const seen: UpdateState[] = []
        updates.subscribe((state) => seen.push(state))
        expect(await updates.startGate()).toEqual({ status: 'current', updateId: 'u1' })
        expect(fake.timerMs).toEqual([CHECK_GATE_MS])
        // The timer is cancelled: firing the timers after it changes nothing.
        expect(fake.pendingTimers()).toBe(0)
        fake.fireTimer()
        expect(updates.state()).toEqual({ status: 'current', updateId: 'u1' })
        expect(seen).toEqual([{ status: 'current', updateId: 'u1' }])
        expect(fake.lines.some((line) => line.includes('E_UPDATES_GATE'))).toBe(false)
    })

    // Review 18, item 3 (probe P25): a foreground event before the gate starts a check at run time. The gate does not
    // take that check over: it waits for its end and then runs its own check, with the rules of the gate.
    it('a_gate_during_a_foreground_check_waits_for_it_and_runs_its_own_check', async () => {
        // b: the foreground check fails; the gate's own check fails too, and the stored pair makes it usable.
        {
            const fake = fakeUpdates({ files: { [URL_FILE]: URL, [STATE_FILE]: stateText(URL, 'running-id', null) } })
            const updates = createUpdates(fake.deps)
            updates.watchForeground()
            const foreground = held<{ type: 'none' }>()
            fake.native.script.check = [foreground.promise, nativeError('E_UPDATES_CHECK', 'no network')]
            fake.foreground()
            const gate = updates.startGate()
            foreground.resolve(Promise.reject(nativeError('E_UPDATES_CHECK', 'no network')) as never)
            expect(await gate).toEqual({ status: 'offline', code: 'E_UPDATES_CHECK', usable: true })
            expect(fake.calls).toEqual(['check', 'check'])
            expect(opensScreens(updates.state())).toBe(true)
        }
        // a: the foreground check stages an update; the gate's own check starts it, as the steps at start do.
        {
            const fake = fakeUpdates({ files: { [URL_FILE]: URL } })
            const updates = createUpdates(fake.deps)
            updates.watchForeground()
            fake.native.script.check = [available('n1'), available('n1')]
            fake.native.script.fetch = [fetched('n1'), fetched('n1')]
            fake.foreground()
            expect(await updates.startGate()).toEqual({ status: 'staged', updateId: 'n1' })
            expect(fake.calls).toEqual(['check', 'fetch', 'check', 'fetch', 'reload'])
        }
    })

    // Task 19: the fixture calls connectUpdates for the server of its start link and then the gate, with no wait between
    // them. The gate's check waits for the URL write of connectUpdates, and the two calls share one check.
    it('a_gate_that_starts_during_connect_checks_the_new_url_one_time', async () => {
        const fake = fakeUpdates()
        const write = held<void>()
        const writeFile = fake.deps.writeFile
        fake.deps.writeFile = (name, text) => (name === URL_FILE ? write.promise.then(() => writeFile(name, text)) : writeFile(name, text))
        fake.native.script.check = [{ type: 'none' }]
        const updates = createUpdates(fake.deps)
        const connected = updates.connectUpdates({ server: 'https://a.example' })
        const gate = updates.startGate()
        write.resolve()
        const current = { status: 'current', updateId: 'running-id' }
        expect(await gate).toEqual(current)
        expect(await connected).toEqual(current)
        expect(fake.calls).toEqual(['check'])
        expect(fake.lines).toContain(`url ${URL}`)
    })

    it('the_gate_gives_offline_when_the_timer_fires_first', async () => {
        for (const [stored, usable] of [
            [stateText(URL, 'running-id', null), true],
            [stateText(URL, 'other-id', null), false],
            [undefined, false],
        ] as const) {
            const files: Record<string, string> = { [URL_FILE]: URL }
            if (stored !== undefined) files[STATE_FILE] = stored
            const fake = fakeUpdates({ files })
            const check = held<{ type: 'none' }>()
            fake.native.script.check = [check.promise]
            const updates = createUpdates(fake.deps)
            const gate = updates.startGate()
            fake.fireTimer()
            const state = await gate
            expect(state, String(stored)).toEqual({ status: 'offline', code: 'E_UPDATES_GATE', usable })
            expect(updates.state()).toEqual(state)
            expect(opensScreens(state)).toBe(usable)
            expect(fake.lines).toContain(`state offline code=E_UPDATES_GATE usable=${usable}`)
            // The check goes on, and its end sets the state.
            const current = nextState(updates, 'current')
            check.resolve({ type: 'none' })
            expect(await current).toEqual({ status: 'current', updateId: 'running-id' })
        }
    })

    it('a_fetch_that_ends_after_the_gate_is_staged_and_does_not_reload', async () => {
        const fake = fakeUpdates({ files: { [URL_FILE]: URL } })
        const check = held<{ type: 'available'; manifest: { id: string } }>()
        const fetch = held<{ type: 'fetched'; manifest: { id: string } }>()
        fake.native.script.check = [check.promise]
        fake.native.script.fetch = [fetch.promise]
        const updates = createUpdates(fake.deps)
        const gate = updates.startGate()
        fake.fireTimer()
        expect((await gate).status).toBe('offline')
        const staged = nextState(updates, 'staged')
        check.resolve(available('n1'))
        fetch.resolve(fetched('n1'))
        expect(await staged).toEqual({ status: 'staged', updateId: 'n1' })
        expect(updates.state()).toEqual({ status: 'staged', updateId: 'n1' })
        expect(fake.calls).toEqual(['check', 'fetch'])
        // No reload, so the state file has no reload id: the guard of Decision 6 is for a reload only.
        expect(storedState(fake.files).reloadedFor ?? null).toBe(null)
    })

    it('a_failure_after_the_gate_sets_its_state', async () => {
        const fake = fakeUpdates({ files: { [URL_FILE]: URL } })
        const check = held<never>()
        fake.native.script.check = [check.promise.then(() => Promise.reject(nativeError('E_UPDATES_CHECK', 'no network')))]
        const updates = createUpdates(fake.deps)
        const gate = updates.startGate()
        fake.fireTimer()
        await gate
        const failed = new Promise<UpdateState>((resolve) => {
            updates.subscribe((state) => {
                if (state.status === 'offline' && state.code === 'E_UPDATES_CHECK') resolve(state)
            })
        })
        check.resolve(undefined as never)
        expect(await failed).toEqual({ status: 'offline', code: 'E_UPDATES_CHECK', usable: false })
    })

    it('apply_update_reloads_only_when_staged', async () => {
        const fake = fakeUpdates({ files: { [URL_FILE]: URL } })
        fake.native.script.check = [{ type: 'none' }]
        const updates = createUpdates(fake.deps)
        await updates.applyUpdate()
        expect(fake.calls).toEqual([])
        await updates.checkUpdates()
        await updates.applyUpdate()
        expect(fake.calls).toEqual(['check'])

        const check = held<{ type: 'available'; manifest: { id: string } }>()
        fake.native.script.check = [check.promise]
        fake.native.script.fetch = [fetched('n1')]
        const gate = updates.startGate()
        fake.fireTimer()
        await gate
        await updates.applyUpdate()
        expect(fake.calls).toEqual(['check', 'check'])
        const staged = nextState(updates, 'staged')
        check.resolve(available('n1'))
        await staged
        await updates.applyUpdate()
        expect(fake.calls).toEqual(['check', 'check', 'fetch', 'reload'])
        // Decision 6: the id is stored before the reload.
        expect(storedState(fake.files)).toEqual({ url: URL, updateId: 'running-id', reloadedFor: 'n1', reloadedFrom: 'running-id' })
    })

    it('each_state_change_calls_each_listener_one_time', async () => {
        const fake = fakeUpdates({ files: { [URL_FILE]: URL } })
        fake.native.script.check = [{ type: 'none' }, { type: 'none' }]
        const updates = createUpdates(fake.deps)
        const first: UpdateState[] = []
        const second: UpdateState[] = []
        updates.subscribe((state) => first.push(state))
        const stop = updates.subscribe((state) => second.push(state))
        await updates.checkUpdates()
        await updates.checkUpdates()
        expect(first).toEqual([{ status: 'current', updateId: 'running-id' }])
        expect(second).toEqual(first)
        stop()
        await updates.disconnectUpdates()
        expect(first).toEqual([{ status: 'current', updateId: 'running-id' }, { status: 'no-server' }])
        expect(second).toHaveLength(1)
    })
})

describe('at run time', () => {
    /** A module whose first check gave `current` at the time 1 000 000, with the foreground checks on. */
    async function started() {
        const fake = fakeUpdates({ files: { [URL_FILE]: URL } })
        fake.native.script.check = [{ type: 'none' }]
        const updates = createUpdates(fake.deps)
        expect(await updates.startGate()).toEqual({ status: 'current', updateId: 'running-id' })
        const stop = updates.watchForeground()
        return { fake, updates, stop }
    }

    it('a_foreground_after_15_minutes_checks_and_stages', async () => {
        const { fake, updates } = await started()
        fake.clock.now += CHECK_INTERVAL_MS + 1
        fake.native.script.check = [available('n1')]
        fake.native.script.fetch = [fetched('n1')]
        const staged = nextState(updates, 'staged')
        fake.foreground()
        expect(await staged).toEqual({ status: 'staged', updateId: 'n1' })
        expect(fake.calls).toEqual(['check', 'check', 'fetch'])
    })

    it('a_foreground_before_15_minutes_does_nothing', async () => {
        const { fake, updates } = await started()
        fake.clock.now += CHECK_INTERVAL_MS
        fake.foreground()
        expect(fake.lines.at(-1)).toBe(`foreground skip lastCheck=${CHECK_INTERVAL_MS}ms`)
        // A check of the module now is a new check, not one that the foreground started.
        fake.native.script.check = [{ type: 'none' }]
        await updates.checkUpdates()
        expect(fake.calls).toEqual(['check', 'check'])
    })

    it('the_module_never_reloads_at_run_time', async () => {
        const { fake, updates } = await started()
        for (const id of ['n1', 'n2', 'n3']) {
            fake.clock.now += CHECK_INTERVAL_MS + 1
            fake.native.script.check = [available(id)]
            fake.native.script.fetch = [fetched(id)]
            fake.foreground()
            // The check that the foreground started is in flight: this call gives its result.
            expect(await updates.checkUpdates()).toEqual({ status: 'staged', updateId: id })
        }
        expect(fake.calls).toEqual(['check', 'check', 'fetch', 'check', 'fetch', 'check', 'fetch'])
    })

    it('a_failed_check_at_run_time_is_logged_and_tried_again_at_the_next_foreground', async () => {
        const { fake, updates } = await started()
        const seen: UpdateState[] = []
        updates.subscribe((state) => seen.push(state))
        fake.clock.now += CHECK_INTERVAL_MS + 1
        fake.native.script.check = [nativeError('E_UPDATES_CHECK', 'no network')]
        fake.foreground()
        expect(await updates.checkUpdates()).toEqual({ status: 'current', updateId: 'running-id' })
        expect(fake.lines).toContain('error code=E_UPDATES_CHECK message=no network')
        expect(updates.state()).toEqual({ status: 'current', updateId: 'running-id' })
        expect(seen).toEqual([])
        // Review 18, item 4: a failed check is tried again at most once a minute. A foreground at once does not check.
        fake.clock.now += RETRY_MS
        fake.foreground()
        expect(fake.lines.at(-1)).toBe(`foreground skip lastFailure=${RETRY_MS}ms`)
        // The next foreground after a minute checks again.
        fake.clock.now += 1
        fake.native.script.check = [{ type: 'none' }]
        fake.foreground()
        await updates.checkUpdates()
        expect(fake.calls).toEqual(['check', 'check', 'check'])
    })

    // Review 18, item 4 (probe P26): the interval is measured on a monotonic clock (the native file gives the time of
    // the host's monotonic clock); a time that goes back is no reason to skip a check.
    it('a_clock_that_goes_back_does_not_stop_the_checks', async () => {
        const { fake, updates } = await started()
        fake.clock.now -= 86_400_000
        fake.native.script.check = [{ type: 'none' }]
        fake.foreground()
        expect(fake.lines).toContain('foreground check')
        // The check that the foreground started is in flight: this call waits for it.
        await updates.checkUpdates()
        expect(fake.calls).toEqual(['check', 'check'])
    })

    // Review 19, item 3: on Android performance.now() stops while the phone sleeps. The interval has passed when the
    // monotonic clock OR the wall clock moved forward by it; a wall clock that steps back is ignored.
    it('a_phone_that_slept_checks_when_the_wall_clock_moved_by_the_interval', async () => {
        const { fake, updates } = await started()
        fake.clock.wall += CHECK_INTERVAL_MS + 1
        fake.native.script.check = [{ type: 'none' }]
        fake.foreground()
        expect(fake.lines.at(-1)).toBe('foreground check')
        await updates.checkUpdates()
        expect(fake.calls).toEqual(['check', 'check'])
    })

    it('a_wall_clock_that_steps_back_is_ignored', async () => {
        const { fake } = await started()
        fake.clock.wall -= 86_400_000
        fake.clock.now += 1000
        fake.foreground()
        expect(fake.lines.at(-1)).toBe('foreground skip lastCheck=1000ms')
        fake.clock.wall += 86_400_000 + CHECK_INTERVAL_MS
        fake.foreground()
        expect(fake.lines.at(-1)).toBe(`foreground skip lastCheck=${CHECK_INTERVAL_MS}ms`)
    })

    it('a_failed_check_is_tried_again_when_the_wall_clock_moved_by_a_minute', async () => {
        const { fake, updates } = await started()
        fake.clock.now += CHECK_INTERVAL_MS + 1
        fake.native.script.check = [nativeError('E_UPDATES_CHECK', 'no network')]
        fake.foreground()
        await updates.checkUpdates()
        fake.clock.wall += RETRY_MS + 1
        fake.native.script.check = [{ type: 'none' }]
        fake.foreground()
        expect(fake.lines.at(-1)).toBe('foreground check')
        await updates.checkUpdates()
        expect(fake.calls).toEqual(['check', 'check', 'check'])
    })

    it('a_refusal_at_run_time_changes_the_state', async () => {
        const { fake, updates } = await started()
        fake.clock.now += CHECK_INTERVAL_MS + 1
        fake.native.script.check = [nativeError('E_UPDATES_REFUSED', MESSAGE_426)]
        const refused = nextState(updates, 'refused')
        fake.foreground()
        expect(await refused).toMatchObject({ status: 'refused', reason: 'update_app', httpStatus: 426 })
    })

    it('an_update_that_the_launcher_did_not_start_keeps_the_state_at_run_time', async () => {
        const { fake, updates } = await started()
        fake.files.set(STATE_FILE, stateText(URL, 'running-id', 'x'))
        fake.clock.now += CHECK_INTERVAL_MS + 1
        fake.native.script.check = [available('x')]
        fake.foreground()
        expect(await updates.checkUpdates()).toEqual({ status: 'current', updateId: 'running-id' })
        expect(fake.calls).toEqual(['check', 'check'])
    })

    it('stopping_the_watch_stops_the_checks', async () => {
        const { fake, stop } = await started()
        expect(fake.foregroundListeners()).toBe(1)
        stop()
        expect(fake.foregroundListeners()).toBe(0)
    })
})

describe('parseConnectLink', () => {
    const request = (server: string, channel?: string) =>
        channel === undefined ? { kind: 'connect-request', server } : { kind: 'connect-request', server, channel }

    it('parse_connect_link_reads_server_and_channel', () => {
        expect(parseConnectLink('app:///?server=https%3A%2F%2Fa.example&channel=staging')).toEqual(request('https://a.example', 'staging'))
        expect(parseConnectLink('app:///?server=https%3A%2F%2Fa.example')).toEqual(request('https://a.example'))
        expect(parseConnectLink('app:///?channel=staging')).toBeUndefined()
        expect(parseConnectLink('app:///?server=')).toBeUndefined()
        expect(parseConnectLink('app:///?server=%E0%A4%A')).toBeUndefined()
        expect(parseConnectLink('app:///')).toBeUndefined()
        expect(parseConnectLink(null)).toBeUndefined()
        expect(parseConnectLink(undefined)).toBeUndefined()
        expect(parseConnectLink('app:///?x=1&server=http%3A%2F%2Fbox.local%3A8080#top')).toEqual(request('http://box.local:8080'))
    })

    // Review 18, item 2: a link never changes the server by itself. It gives a pending request, which the module does
    // not apply: the app asks the user and then calls connectUpdates(request).
    it('a_link_gives_only_a_pending_request', async () => {
        const fake = fakeUpdates({ files: { [URL_FILE]: URL } })
        createUpdates(fake.deps)
        const pending = parseConnectLink('app:///?server=https%3A%2F%2Fb.example')
        expect(pending).toEqual(request('https://b.example'))
        expect(Object.isFrozen(pending)).toBe(true)
        expect(fake.files.get(URL_FILE)).toBe(URL)
        expect(fake.calls).toEqual([])
        // The app applies it after the user agrees: confirmConnect gives the options.
        fake.native.script.check = [{ type: 'none' }]
        const updates = createUpdates(fake.deps)
        if (!pending) throw new Error('no pending request')
        expect(await updates.connectUpdates(confirmConnect(pending))).toEqual({ status: 'current', updateId: 'running-id' })
        expect(fake.files.get(URL_FILE)).toBe('https://b.example/ota/v1/production/hbc-99')
    })

    // Review 19, item 4: a request is opaque to connectUpdates. Only confirmConnect, which the app calls after it asked
    // the user, gives the options; connectUpdates refuses the request itself (also at run time, for a cast).
    it('connect_updates_does_not_take_a_request', async () => {
        const fake = fakeUpdates()
        const updates = createUpdates(fake.deps)
        const pending = parseConnectLink('app:///?server=https%3A%2F%2Fb.example&channel=beta')
        if (!pending) throw new Error('no pending request')
        expect(pending.server).toBe('https://b.example')
        expect(confirmConnect(pending)).toEqual({ server: 'https://b.example', channel: 'beta' })
        // @ts-expect-error a ConnectRequest is not ConnectOptions
        const refused = await updates.connectUpdates(pending).catch((e: unknown) => e)
        expect(refused).toBeInstanceOf(TypeError)
        expect(fake.files.size).toBe(0)
        expect(fake.calls).toEqual([])
    })

    // Review 18, item 2 (probe P27): the query is read only before a `#`.
    it('the_query_is_read_only_before_a_hash', () => {
        expect(parseConnectLink('app:///#frag?server=https%3A%2F%2Fevil.example')).toBeUndefined()
        expect(parseConnectLink('app:///?channel=a#x&server=https%3A%2F%2Fevil.example')).toBeUndefined()
        expect(parseConnectLink('app:///?server=https%3A%2F%2Fa.example#&server=https%3A%2F%2Fevil.example')).toEqual(
            request('https://a.example')
        )
    })

    // Review 18, item 2 (probe P27): a punycode host (an `xn--` label) can look like another name: refused unless the
    // app's own code allows it.
    it('a_punycode_host_is_refused_unless_the_app_allows_it', async () => {
        for (const server of ['https://xn--pple-43d.com', 'https://a.xn--p1ai', 'https://XN--pple-43d.com/p']) {
            expect(() => updatesUrl(server, 'production', 99), server).toThrow(UpdatesError)
        }
        expect(updatesUrl('https://xn--pple-43d.com', 'production', 99, { allowPunycode: true })).toBe(
            'https://xn--pple-43d.com/ota/v1/production/hbc-99'
        )
        const fake = fakeUpdates()
        const updates = createUpdates(fake.deps)
        const refused = await updates.connectUpdates({ server: 'https://xn--pple-43d.com' }).catch((e: unknown) => e)
        expect((refused as UpdatesError).code).toBe('invalid_server_url')
        expect(fake.files.size).toBe(0)
        fake.native.script.check = [{ type: 'none' }]
        await updates.connectUpdates({ server: 'https://xn--pple-43d.com', allowPunycode: true })
        expect(fake.files.get(URL_FILE)).toBe('https://xn--pple-43d.com/ota/v1/production/hbc-99')
    })
})

describe('the web file', () => {
    it('the_web_file_is_disabled', async () => {
        const web = await import('../src/updates.ts')
        expect(await web.checkUpdates()).toEqual({ status: 'disabled' })
        expect(await web.startGate()).toEqual({ status: 'disabled' })
        expect(await web.connectUpdates({ server: 'https://a.example' })).toEqual({ status: 'disabled' })
        expect(web.updateState()).toEqual({ status: 'disabled' })
        expect(web.running).toEqual({ updateId: '', embedded: false, fingerprint: '', bytecodeVersion: 0 })
        expect(web.opensScreens({ status: 'current', updateId: 'u1' })).toBe(true)
        expect(web.parseConnectLink('app:///?server=https%3A%2F%2Fa.example')).toEqual({ kind: 'connect-request', server: 'https://a.example' })
        expect(web.CHECK_GATE_MS).toBe(3000)
        const stop = web.watchForeground()
        stop()
        web.subscribe(() => {})()
        await web.applyUpdate()
        await web.disconnectUpdates()
        // Task 19: an app can send the module's lines to its own log (the native e2e fixture does).
        web.setUpdatesLog(() => {})
        web.setUpdatesLog(undefined)
    })
})

describe('review 17', () => {
    /** The event of the next call of `native[name]()`. */
    function called(native: FakeNative, name: 'check' | 'fetch'): Promise<void> {
        return new Promise((resolve) => {
            const scripted = native[name]
            native[name] = (() => {
                native[name] = scripted as never
                resolve()
                return scripted()
            }) as never
        })
    }

    /** The count of `reload` in `calls`. */
    const reloads = (calls: string[]) => calls.filter((call) => call === 'reload').length

    const NOT_APPLIED: UpdateState = { status: 'offline', code: 'E_UPDATES_NOT_APPLIED', usable: false }

    // P17: each start is a new module over the same files, as a reload gives; the launcher never runs what was fetched.
    // Ruling after Task 18: at most one reload in each start sequence (a start and the start that its reload gives).
    it('a_server_that_alternates_ids_gets_at_most_one_reload_in_each_start_sequence', async () => {
        const fake = fakeUpdates({ files: { [URL_FILE]: URL } })
        const states: UpdateState[] = []
        for (let start = 0; start < 6; start += 1) {
            const id = start % 2 === 0 ? 'A' : 'B'
            fake.native.script.check.push(available(id))
            if (start % 2 === 0) fake.native.script.fetch.push(fetched(id))
            states.push(await createUpdates(fake.deps).checkUpdates())
        }
        expect(reloads(fake.calls)).toBe(3)
        const staged = (id: string): UpdateState => ({ status: 'staged', updateId: id })
        expect(states).toEqual([staged('A'), NOT_APPLIED, staged('A'), NOT_APPLIED, staged('A'), NOT_APPLIED])
    })

    // P18: the fetch gives another id than the check.
    it('a_fetch_id_that_is_not_the_check_id_gets_at_most_one_reload_in_each_start_sequence', async () => {
        const fake = fakeUpdates({ files: { [URL_FILE]: URL } })
        fake.native.script.check = [available('A'), available('A'), available('A'), available('A')]
        fake.native.script.fetch = [fetched('B0'), fetched('B0')]
        for (let start = 0; start < 4; start += 1) await createUpdates(fake.deps).checkUpdates()
        expect(fake.calls).toEqual(['check', 'fetch', 'reload', 'check', 'check', 'fetch', 'reload', 'check'])
    })

    // Ruling after Task 18: the guard holds only for the id that it guards. A newer release of the server is tried at
    // the next start, so the app does not stay on E_UPDATES_NOT_APPLIED.
    it('a_newer_release_after_a_reload_that_did_not_apply_is_tried_at_the_next_start', async () => {
        const fake = fakeUpdates({ files: { [URL_FILE]: URL } })
        fake.native.script.check = [available('A')]
        fake.native.script.fetch = [fetched('A')]
        await createUpdates(fake.deps).checkUpdates()
        // The launcher still runs the bundle from before the reload, and the server has a newer release N.
        fake.native.script.check = [available('N')]
        expect(await createUpdates(fake.deps).checkUpdates()).toEqual(NOT_APPLIED)
        expect(storedState(fake.files)).toEqual({ url: URL, updateId: null, reloadedFor: null, reloadedFrom: null })
        fake.native.script.check = [available('N')]
        fake.native.script.fetch = [fetched('N')]
        expect(await createUpdates(fake.deps).checkUpdates()).toEqual({ status: 'staged', updateId: 'N' })
        expect(fake.calls).toEqual(['check', 'fetch', 'reload', 'check', 'check', 'fetch', 'reload'])
        expect(storedState(fake.files).reloadedFor).toBe('N')
    })

    it('the_guarded_id_keeps_the_guard_at_each_start', async () => {
        const fake = fakeUpdates({ files: { [URL_FILE]: URL } })
        fake.native.script.check = [available('A')]
        fake.native.script.fetch = [fetched('A')]
        await createUpdates(fake.deps).checkUpdates()
        for (let start = 0; start < 3; start += 1) {
            fake.native.script.check = [available('A')]
            expect(await createUpdates(fake.deps).checkUpdates()).toEqual(NOT_APPLIED)
        }
        expect(reloads(fake.calls)).toBe(1)
        expect(storedState(fake.files)).toMatchObject({ reloadedFor: 'A', reloadedFrom: 'running-id' })
    })

    it('a_start_that_found_the_guard_does_not_reload_for_another_check', async () => {
        const fake = fakeUpdates({ files: { [URL_FILE]: URL } })
        fake.native.script.check = [available('A')]
        fake.native.script.fetch = [fetched('A')]
        await createUpdates(fake.deps).checkUpdates()
        const updates = createUpdates(fake.deps)
        fake.native.script.check = [available('N')]
        expect(await updates.checkUpdates()).toEqual(NOT_APPLIED)
        fake.native.script.check = [available('N')]
        expect(await updates.checkUpdates()).toEqual(NOT_APPLIED)
        expect(fake.calls).toEqual(['check', 'fetch', 'reload', 'check', 'check'])
    })

    it('a_launcher_that_runs_the_new_bundle_lets_the_next_update_reload', async () => {
        const first = fakeUpdates({ updateId: 'old', files: { [URL_FILE]: URL } })
        first.native.script.check = [available('A')]
        first.native.script.fetch = [fetched('A')]
        await createUpdates(first.deps).checkUpdates()
        // The launcher started A: the next start may reload for B.
        const second = fakeUpdates({ updateId: 'A', files: Object.fromEntries(first.files) })
        second.native.script.check = [available('B')]
        second.native.script.fetch = [fetched('B')]
        await createUpdates(second.deps).checkUpdates()
        expect(second.calls).toEqual(['check', 'fetch', 'reload'])
        // A start that gets `none` clears the mark.
        const third = fakeUpdates({ updateId: 'A', files: Object.fromEntries(second.files) })
        third.native.script.check = [{ type: 'none' }]
        await createUpdates(third.deps).checkUpdates()
        expect(storedState(third.files)).toEqual({ url: URL, updateId: 'A', reloadedFor: null, reloadedFrom: null })
    })

    // P19: a manifest id that is not a text is refused, with no reload.
    it('a_manifest_id_that_is_not_a_text_is_refused_with_no_reload', async () => {
        for (const manifest of [{ id: 7 }, { id: '' }, null, {}]) {
            const atCheck = fakeUpdates({ files: { [URL_FILE]: URL } })
            atCheck.native.script.check = [{ type: 'available', manifest } as never]
            expect(await createUpdates(atCheck.deps).checkUpdates(), JSON.stringify(manifest)).toEqual({
                status: 'offline',
                code: 'E_UPDATES_CHECK',
                usable: false,
            })
            expect(atCheck.calls).toEqual(['check'])

            const atFetch = fakeUpdates({ files: { [URL_FILE]: URL } })
            atFetch.native.script.check = [available('A')]
            atFetch.native.script.fetch = [{ type: 'fetched', manifest } as never]
            expect(await createUpdates(atFetch.deps).checkUpdates()).toEqual({ status: 'offline', code: 'E_UPDATES_FETCH', usable: false })
            expect(atFetch.calls).toEqual(['check', 'fetch'])
            expect(atFetch.files.has(STATE_FILE)).toBe(false)
        }
    })

    // P20: connectUpdates during a check of the old server.
    it('connect_during_a_check_starts_its_own_check_and_drops_the_old_result', async () => {
        const fake = fakeUpdates({ files: { [URL_FILE]: URL } })
        const old = held<{ type: 'available'; manifest: { id: string } }>()
        fake.native.script.check = [old.promise, { type: 'none' }]
        const updates = createUpdates(fake.deps)
        const checking = called(fake.native, 'check')
        const first = updates.checkUpdates()
        await checking
        const second = updates.connectUpdates({ server: 'https://b.example' })
        const B = 'https://b.example/ota/v1/production/hbc-99'
        expect(await second).toEqual({ status: 'current', updateId: 'running-id' })
        expect(fake.calls).toEqual(['check', 'check'])
        old.resolve(available('X'))
        await first
        // The old check fetched nothing and wrote nothing.
        expect(fake.calls).toEqual(['check', 'check'])
        expect(storedState(fake.files)).toEqual({ url: B, updateId: 'running-id', reloadedFor: null, reloadedFrom: null })
        expect(updates.state()).toEqual({ status: 'current', updateId: 'running-id' })
    })

    // P20: disconnectUpdates during a fetch.
    it('disconnect_during_a_fetch_drops_its_result', async () => {
        const fake = fakeUpdates({ files: { [URL_FILE]: URL } })
        const fetch = held<{ type: 'fetched'; manifest: { id: string } }>()
        fake.native.script.check = [available('X')]
        fake.native.script.fetch = [fetch.promise]
        const updates = createUpdates(fake.deps)
        const fetching = called(fake.native, 'fetch')
        const check = updates.checkUpdates()
        await fetching
        await updates.disconnectUpdates()
        fetch.resolve(fetched('X'))
        expect(await check).toEqual({ status: 'no-server' })
        expect(fake.calls).toEqual(['check', 'fetch'])
        expect(fake.files.get(URL_FILE)).toBe('')
        expect(fake.files.get(STATE_FILE)).toBe('')
        expect(updates.state()).toEqual({ status: 'no-server' })
    })
})

describe('running', () => {
    it('running_has_the_ids_of_the_binary', () => {
        const fake = fakeUpdates({ updateId: 'u1', isEmbeddedLaunch: true, runtimeVersion: 'f'.repeat(20), bytecodeVersion: 99 })
        expect(createUpdates(fake.deps).running).toEqual({ updateId: 'u1', embedded: true, fingerprint: 'f'.repeat(20), bytecodeVersion: 99 })
        const unknown = fakeUpdates({ updateId: null, runtimeVersion: null, bytecodeVersion: undefined })
        expect(createUpdates(unknown.deps).running).toEqual({ updateId: '', embedded: false, fingerprint: '', bytecodeVersion: 0 })
    })
})

// A close 4005 (`onStale`) while the server still names an update that this device refused: the app runs the update
// before it (the launch rollback), and the sync server refuses that update until the operator withdraws the release
// (spec 5c section 14). The state says "wait", not "update".
describe('after a close 4005', () => {
    const BAD = () => nativeError('E_UPDATES_BAD_UPDATE', JSON.stringify({ id: 'X', reason: 'Error: throw before the root layout' }))
    const WAIT: UpdateState = {
        status: 'refused',
        reason: 'bad_update',
        message: 'This update failed on this device. Wait until the server withdraws it.',
        stale: true,
    }

    it('the_state_after_a_stale_close_says_wait_only_for_a_refused_update', () => {
        const vectors: [UpdateState, UpdateState][] = [
            [{ status: 'offline', code: 'E_UPDATES_BAD_UPDATE', usable: true }, WAIT],
            [{ status: 'refused', reason: 'bad_update', message: 'This update failed on this device.' }, WAIT],
            [{ status: 'offline', code: 'E_UPDATES_CHECK', usable: true }, { status: 'offline', code: 'E_UPDATES_CHECK', usable: true }],
            [{ status: 'staged', updateId: 'X' }, { status: 'staged', updateId: 'X' }],
            [{ status: 'current', updateId: 'A' }, { status: 'current', updateId: 'A' }],
            [
                { status: 'refused', reason: 'update_app', message: 'a new binary' },
                { status: 'refused', reason: 'update_app', message: 'a new binary' },
            ],
            [{ status: 'disabled' }, { status: 'disabled' }],
        ]
        for (const [state, after] of vectors) expect(stateAfterStale(state)).toEqual(after)
        expect(opensScreens(WAIT)).toBe(false)
    })

    it('a_stale_close_with_the_pair_gives_the_wait_state', async () => {
        const fake = fakeUpdates({ updateId: 'A', files: { [URL_FILE]: URL, [STATE_FILE]: stateText(URL, 'A', null) } })
        const updates = createUpdates(fake.deps)
        fake.native.script.check = [BAD()]
        // The pair rule opens the app on A (final review, S1)...
        expect(await updates.checkUpdates()).toEqual({ status: 'offline', code: 'E_UPDATES_BAD_UPDATE', usable: true })
        // ...and the sync server refuses A with 4005: the check of `onStale` gives the wait state.
        fake.native.script.check = [BAD()]
        expect(await updates.checkAfterStale()).toEqual(WAIT)
        expect(updates.state()).toEqual(WAIT)
        expect(fake.calls).toEqual(['check', 'check'])
    })

    it('a_stale_close_with_no_pair_gives_the_wait_state', async () => {
        const fake = fakeUpdates({ updateId: 'A', files: { [URL_FILE]: URL } })
        fake.native.script.check = [BAD()]
        expect(await createUpdates(fake.deps).checkAfterStale()).toEqual(WAIT)
    })

    it('a_stale_close_with_a_new_release_fetches_it', async () => {
        const fake = fakeUpdates({ updateId: 'A', files: { [URL_FILE]: URL } })
        fake.native.script.check = [available('B')]
        fake.native.script.fetch = [fetched('B')]
        expect(await createUpdates(fake.deps).checkAfterStale()).toEqual({ status: 'staged', updateId: 'B' })
        expect(fake.calls).toEqual(['check', 'fetch', 'reload'])
    })

    // Review: a foreground check that is in flight at the 4005 is not taken over (its mode keeps a refusal with the pair
    // and a fetched update from the shell): checkAfterStale waits for it and runs its own check, as the gate does.
    it('a_stale_close_during_a_foreground_check_runs_its_own_check', async () => {
        {
            const fake = fakeUpdates({ updateId: 'A', files: { [URL_FILE]: URL, [STATE_FILE]: stateText(URL, 'A', null) } })
            const updates = createUpdates(fake.deps)
            updates.watchForeground()
            const foreground = held<{ type: 'none' }>()
            fake.native.script.check = [foreground.promise, BAD()]
            fake.foreground()
            const after = updates.checkAfterStale()
            foreground.resolve(Promise.reject(BAD()) as never)
            expect(await after).toEqual(WAIT)
            expect(fake.calls).toEqual(['check', 'check'])
        }
        {
            const fake = fakeUpdates({ updateId: 'A', files: { [URL_FILE]: URL } })
            const updates = createUpdates(fake.deps)
            updates.watchForeground()
            fake.native.script.check = [available('B'), available('B')]
            fake.native.script.fetch = [fetched('B'), fetched('B')]
            fake.foreground()
            expect(await updates.checkAfterStale()).toEqual({ status: 'staged', updateId: 'B' })
            expect(fake.calls).toEqual(['check', 'fetch', 'check', 'fetch', 'reload'])
        }
    })

    // The sync connection stays stale, so a later check that the server still refuses keeps the wait state.
    it('a_later_check_keeps_the_wait_state', async () => {
        const fake = fakeUpdates({ updateId: 'A', files: { [URL_FILE]: URL } })
        const updates = createUpdates(fake.deps)
        updates.watchForeground()
        fake.native.script.check = [BAD()]
        expect(await updates.checkAfterStale()).toEqual(WAIT)
        fake.native.script.check = [BAD()]
        fake.foreground()
        fake.native.script.check = [BAD()]
        expect(await updates.checkUpdates()).toEqual(WAIT)
        expect(updates.state()).toEqual(WAIT)
    })

    // A change of server during the check drops its result: the refusal of the old server is no wait for the new one.
    it('a_stale_check_of_an_old_server_gives_no_wait_state', async () => {
        const fake = fakeUpdates({ updateId: 'A', files: { [URL_FILE]: URL, [STATE_FILE]: stateText(URL, 'A', null) } })
        const updates = createUpdates(fake.deps)
        fake.native.script.check = [BAD()]
        expect(await updates.checkUpdates()).toEqual({ status: 'offline', code: 'E_UPDATES_BAD_UPDATE', usable: true })
        const check = held<never>()
        const newCheck = held<{ type: 'none' }>()
        fake.native.script.check = [check.promise.then(() => Promise.reject(BAD())), newCheck.promise]
        const after = updates.checkAfterStale()
        // The check runs (its file reads end in a few microtasks) before the server changes.
        const ran = async (count: number) => {
            for (let turn = 0; turn < 100 && fake.calls.length < count; turn += 1) await Promise.resolve()
            expect(fake.calls).toHaveLength(count)
        }
        await ran(2)
        // The new server's check is in flight when the old one ends: the old refusal must not become the wait state.
        const connected = updates.connectUpdates({ server: 'https://b.example' })
        await ran(3)
        check.resolve(undefined as never)
        expect(await after).not.toEqual(WAIT)
        expect(updates.state()).not.toEqual(WAIT)
        newCheck.resolve({ type: 'none' })
        expect(await connected).toEqual({ status: 'current', updateId: 'A' })
    })

    it('the_web_file_is_disabled_after_a_stale_close', async () => {
        const web = await import('../src/updates.ts')
        expect(await web.checkAfterStale()).toEqual({ status: 'disabled' })
    })
})
