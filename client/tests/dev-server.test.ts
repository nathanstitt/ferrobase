// The default server of a debug bundle: the origin that the bundle came from (Task 20).
import { afterEach, describe, expect, it, vi } from 'vitest'
import { devServerUrl as webDevServerUrl, fromBundleOrigin } from '../src/dev-server.ts'

describe('fromBundleOrigin', () => {
    it.each([
        ['http://localhost:8081/', 'http://localhost:8081', 'ws://localhost:8081/ws'],
        ['http://10.0.2.2:8080/', 'http://10.0.2.2:8080', 'ws://10.0.2.2:8080/ws'],
        ['http://192.168.1.20:8080/', 'http://192.168.1.20:8080', 'ws://192.168.1.20:8080/ws'],
        ['https://192.168.1.20:8443/', 'https://192.168.1.20:8443', 'wss://192.168.1.20:8443/ws'],
        ['http://[fe80::1]:8080/', 'http://[fe80::1]:8080', 'ws://[fe80::1]:8080/ws'],
    ])('%s', (url, http, ws) => {
        expect(fromBundleOrigin(url)).toEqual({ http, ws })
    })

    it.each(['not a url', '', 'file:///data/app/index.bundle', 'http://user@10.0.2.2:8080/', 'http://user:pass@10.0.2.2:8080/', 'ftp://10.0.2.2/'])(
        'gives null for %j',
        (url) => {
            expect(fromBundleOrigin(url)).toBeNull()
        }
    )
})

describe('devServerUrl', () => {
    afterEach(() => {
        vi.resetModules()
        Reflect.deleteProperty(globalThis, '__DEV__')
        Reflect.deleteProperty(globalThis, '__ferrobase_dev_server__')
    })

    it('is null on the web and in Node', () => {
        expect(webDevServerUrl()).toBeNull()
    })

    // The stand-in for the dev shell: it keeps React Native's `getDevServer()` answer on `globalThis`.
    async function native(dev: boolean, answer: { url: string; bundleLoadedFromServer: boolean } | undefined) {
        Object.defineProperty(globalThis, '__DEV__', { value: dev, configurable: true, writable: true })
        Object.defineProperty(globalThis, '__ferrobase_dev_server__', { value: answer, configurable: true, writable: true })
        vi.resetModules()
        return (await import('../src/dev-server.native.ts')).devServerUrl()
    }

    it('takes the origin of a bundle that a server sent', async () => {
        expect(await native(true, { url: 'http://10.0.2.2:8081/', bundleLoadedFromServer: true })).toEqual({
            http: 'http://10.0.2.2:8081',
            ws: 'ws://10.0.2.2:8081/ws',
        })
    })

    it('is null for an embedded bundle', async () => {
        expect(await native(true, { url: 'http://localhost:8081/', bundleLoadedFromServer: false })).toBeNull()
    })

    it('is null when no dev shell ran', async () => {
        expect(await native(true, undefined)).toBeNull()
    })

    it('is null in a production bundle', async () => {
        expect(await native(false, { url: 'http://localhost:8081/', bundleLoadedFromServer: true })).toBeNull()
    })
})
