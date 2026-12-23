import { describe, expect, test } from 'vitest'
import type { BuildIdentity, ClientPackageEntry, PackageHelpTopic } from 'ferrobase:packages'
import {
    EMPTY_IMAGE_URI,
    fetchHelpValues,
    findHelpTopic,
    findSettingsScreen,
    helpLinkTarget,
    helpTopics,
    helpValuesLoader,
    isApplePlatform,
    navigation,
    resolveHelpImage,
    searchHelpTopics,
    substituteHelpTokens,
    translateShortcutGlyphs,
    visibleHelpTopics,
} from '../src/packages.ts'

const noBody = () => Promise.resolve({ default: '', images: {} })

function topic(name: string, id: string, extra: Partial<PackageHelpTopic> = {}): PackageHelpTopic {
    return { id: `${name}:${id}`, topic: id, title: id, summary: '', tags: [], order: null, hiddenWhen: null, load: noBody, ...extra }
}

// A literal list of three packages, in the order of the build's list: not sorted.
const list: readonly ClientPackageEntry[] = [
    {
        name: 'notes',
        version: '1.0.0',
        mount: '/notes',
        publicMount: '/p/notes',
        nav: { label: 'B', icon: 'note', order: 20 },
        settings: [{ id: 'general', label: 'General', load: () => Promise.resolve({ default: undefined }) }],
        help: [topic('notes', 'sharing', { order: 2 }), topic('notes', 'getting-started', { order: 1 })],
    },
    {
        name: 'mail',
        version: '2.0.0',
        mount: null,
        publicMount: null,
        nav: { label: 'Z', icon: 'mail', order: 10 },
        settings: [],
        help: [topic('mail', 'imap')],
    },
    {
        name: 'books',
        version: '0.1.0',
        mount: '/books',
        publicMount: null,
        nav: { label: 'A', icon: 'book', order: 10 },
        settings: [],
        help: [],
    },
]

describe('navigation', () => {
    test('K1 navigation is ordered and has the mounts', () => {
        const entries = navigation(list)
        expect(entries.map(entry => entry.label)).toEqual(['A', 'Z', 'B'])
        expect(entries.map(entry => entry.href)).toEqual(['/books', null, '/notes'])
        expect(entries.map(entry => entry.package)).toEqual(['books', 'mail', 'notes'])
    })

    test('K1 a package with no nav is not listed, and equal orders and labels go by name', () => {
        const bare: ClientPackageEntry = { name: 'bare', version: '1', mount: '/bare', publicMount: null, nav: null, settings: [], help: [] }
        const twin = (name: string): ClientPackageEntry => ({ ...bare, name, nav: { label: 'Same', icon: 'x', order: 1 } })
        expect(navigation([bare, twin('b'), twin('a')]).map(entry => entry.package)).toEqual(['a', 'b'])
    })
})

describe('lookups', () => {
    test('K2 help topics and their lookup', () => {
        expect(helpTopics(list).map(entry => entry.id)).toEqual(['mail:imap', 'notes:sharing', 'notes:getting-started'])
        expect(findHelpTopic(list, 'notes:getting-started')?.topic).toBe('getting-started')
        expect(findHelpTopic(list, 'notes:none')).toBeUndefined()
        expect(findHelpTopic(list, 'none')).toBeUndefined()
    })

    test('K3 settings lookup', () => {
        expect(findSettingsScreen(list, 'notes', 'general')?.label).toBe('General')
        expect(findSettingsScreen(list, 'mail', 'general')).toBeUndefined()
        expect(findSettingsScreen(list, 'notes', 'other')).toBeUndefined()
    })
})

describe('search', () => {
    const sharing = topic('notes', 'sharing', { title: 'Sharing notes', tags: ['share'] })
    const started = topic('notes', 'started', { title: 'Getting started', summary: 'share a note' })
    const topics = [started, sharing]

    test('K4 search ranks as tinycld does', () => {
        const found = searchHelpTopics(topics, 'share')
        expect(found.map(result => result.topic.title)).toEqual(['Sharing notes', 'Getting started'])
        // `share` is no word start of `Sharing` (F15), so the title adds nothing: the tag word start (25) and the summary word start (20).
        expect(found.map(result => result.score)).toEqual([25, 20])
        expect(searchHelpTopics(topics, 'xyz')).toEqual([])
    })

    test('K4 an empty query gives all with score 0 in order', () => {
        const found = searchHelpTopics(topics, '  ')
        expect(found.map(result => result.topic.id)).toEqual(['notes:started', 'notes:sharing'])
        expect(found.map(result => result.score)).toEqual([0, 0])
    })

    test('K4 a loaded body adds 1, and every term must match', () => {
        const bodies = new Map([['notes:started', 'how to share']])
        expect(searchHelpTopics(topics, 'share', bodies).map(result => result.score)).toEqual([25, 21])
        expect(searchHelpTopics(topics, 'share started', bodies).map(result => result.topic.id)).toEqual(['notes:started'])
    })
})

describe('links', () => {
    test('K5 help links', () => {
        expect(helpLinkTarget('help://notes:sharing')).toBe('notes:sharing')
        expect(helpLinkTarget('help://notes')).toBeNull()
        expect(helpLinkTarget('help://:x')).toBeNull()
        expect(helpLinkTarget('https://x')).toBeNull()
    })
})

describe('tokens', () => {
    const body = 'Server: `{{server-host}}`\n```\nimap://{{mail-host}}\n```'

    test('K6 tokens', () => {
        const values = { serverHost: 'acme.test', tokens: { 'mail-host': 'imap.acme.test' } }
        expect(substituteHelpTokens(body, values)).toBe('Server: `acme.test`\n```\nimap://imap.acme.test\n```')
        expect(substituteHelpTokens(body, { ...values, serverHost: null })).toContain('`your-ferrobase-hostname`')
        expect(substituteHelpTokens(body, { serverHost: 'a', tokens: { 'mail-host': null } })).toContain('imap://your-mail-host')
        expect(substituteHelpTokens(body, { serverHost: 'a', tokens: {} })).toContain('imap://your-mail-host')
        expect(substituteHelpTokens('{{Not A Token}}', values)).toBe('{{Not A Token}}')
    })
})

describe('visibility and values', () => {
    const hidden = topic('mail', 'a', { hiddenWhen: 'pkg.mail.hideImap' })
    const shown = topic('mail', 'b', { hiddenWhen: '!pkg.mail.hideImap' })
    const plain = topic('mail', 'c')
    const all = [hidden, shown, plain]
    const ids = (topics: readonly PackageHelpTopic[]) => topics.map(entry => entry.topic)

    test('K10 visibility', () => {
        expect(ids(visibleHelpTopics(all, { 'pkg.mail.hideImap': true }))).toEqual(['b', 'c'])
        expect(ids(visibleHelpTopics(all, { 'pkg.mail.hideImap': false }))).toEqual(['a', 'c'])
        expect(ids(visibleHelpTopics(all, {}))).toEqual(['a', 'b', 'c'])
    })

    test('K10 fetchHelpValues sends the connect token and gives the JSON', async () => {
        const reasons: string[] = []
        const requests: { url: string; authorization: string | null }[] = []
        const fetcher: typeof fetch = async (input, init) => {
            requests.push({ url: String(input), authorization: new Headers(init?.headers).get('authorization') })
            return Response.json({ tokens: { 'mail-host': 'imap.acme.test', none: null }, conditions: { 'pkg.mail.x': true } })
        }
        const values = await fetchHelpValues(
            'https://acme.test/',
            reason => {
                reasons.push(reason)
                return 'tok'
            },
            fetcher
        )
        expect(reasons).toEqual(['connect'])
        expect(requests).toEqual([{ url: 'https://acme.test/api/packages/help-values', authorization: 'Bearer tok' }])
        expect(values).toEqual({ tokens: { 'mail-host': 'imap.acme.test', none: null }, conditions: { 'pkg.mail.x': true } })
    })

    test('K10 a 401, a network error and a missing token give empty maps', async () => {
        const empty = { tokens: {}, conditions: {} }
        const unauthorized: typeof fetch = async () => new Response('no', { status: 401 })
        const broken: typeof fetch = async () => {
            throw new TypeError('network')
        }
        expect(await fetchHelpValues('https://a.test', () => 'tok', unauthorized)).toEqual(empty)
        expect(await fetchHelpValues('https://a.test', () => 'tok', broken)).toEqual(empty)
        expect(await fetchHelpValues('https://a.test', () => null, async () => Response.json({ tokens: { a: 'b' }, conditions: {} }))).toEqual(empty)
    })

    test('K10 an answer of a wrong shape keeps only its valid entries', async () => {
        const answer = (body: string): typeof fetch => async () => new Response(body, { status: 200, headers: { 'content-type': 'application/json' } })
        const values = (body: string) => fetchHelpValues('https://a.test', () => 'tok', answer(body))
        expect(await values('{"tokens":{"a":1,"b":"x","c":null,"d":[]},"conditions":{"p":"x","q":true,"r":0}}')).toEqual({
            tokens: { b: 'x', c: null },
            conditions: { q: true },
        })
        expect(await values('{"tokens":["x"],"conditions":"y"}')).toEqual({ tokens: {}, conditions: {} })
        expect(await values('[1,2]')).toEqual({ tokens: {}, conditions: {} })
        expect(await values('null')).toEqual({ tokens: {}, conditions: {} })
        expect(await values('not json')).toEqual({ tokens: {}, conditions: {} })
    })

    test('helpValuesLoader keeps an answer, gives a failure as empty values once, and asks again after retry', async () => {
        const empty = { tokens: {}, conditions: {} }
        const answers: (() => Promise<Response>)[] = [
            async () => new Response('down', { status: 503 }),
            async () => {
                throw new TypeError('network')
            },
            async () => Response.json({ tokens: { host: 'h' }, conditions: {} }),
        ]
        let requests = 0
        const fetcher: typeof fetch = () => {
            const answer = answers[requests]
            requests += 1
            if (answer === undefined) throw new Error('no answer left')
            return answer()
        }
        const loader = helpValuesLoader('https://a.test', () => 'tok', fetcher)
        const first = loader.load()
        // One promise until the next retry: a page that renders again with `use` gets the same one.
        expect(loader.load()).toBe(first)
        expect(await first).toEqual(empty)
        expect(loader.load()).toBe(first)
        expect(requests).toBe(1)
        // A failure is not kept for the session: after a retry the next load asks again.
        loader.retry()
        expect(await loader.load()).toEqual(empty)
        expect(requests).toBe(2)
        loader.retry()
        const answered = loader.load()
        expect(await answered).toEqual({ tokens: { host: 'h' }, conditions: {} })
        expect(requests).toBe(3)
        // An answer is kept: a retry after it asks nothing.
        loader.retry()
        expect(loader.load()).toBe(answered)
        expect(requests).toBe(3)
    })
})

describe('images', () => {
    const images = { 'images/a.png': 'u1', 'images/a.dark.png': 'u2', 'images/c.png': 3 }

    test('K7 images', () => {
        expect(resolveHelpImage(images, './images/a.png', 'dark')).toBe('u2')
        expect(resolveHelpImage(images, './images/a.png', 'light')).toBe('u1')
        expect(resolveHelpImage(images, 'images/c.png', 'dark')).toBe(3)
        expect(resolveHelpImage(images, '../a.png', 'light')).toBe(EMPTY_IMAGE_URI)
        expect(resolveHelpImage(images, 'images/b.png', 'light')).toBe(EMPTY_IMAGE_URI)
        expect(resolveHelpImage(images, 'https://x/a.png', 'dark')).toBe('https://x/a.png')
        expect(resolveHelpImage(images, '/a.png', 'dark')).toBe('/a.png')
    })
})

describe('glyphs', () => {
    const text = 'Press ⌘⇧S or ⌥A. `⌘K` stays.\n```\n⌘\n```'

    test('K8 glyphs', () => {
        expect(translateShortcutGlyphs(text, false)).toBe('Press Ctrl+Shift+S or Alt+A. `⌘K` stays.\n```\n⌘\n```')
        expect(translateShortcutGlyphs(text, true)).toBe(text)
        // A glyph with no key after it is the name alone.
        expect(translateShortcutGlyphs('Hold ⌥ and drag.', false)).toBe('Hold Alt and drag.')
    })

    test('K8 every form of code keeps its glyph', () => {
        const forms = [
            'A ``span with ` and ⌘`` stays.',
            '~~~\n⌘C\n~~~',
            '````\n```\n⌘C\n````',
            'Text:\n\n    ⌘C in an indented block\n\tand ⇧ in a tab line',
            '```\nnever closed ⌘',
        ]
        for (const form of forms) expect(translateShortcutGlyphs(form, false)).toBe(form)
        // The text around each form is translated.
        expect(translateShortcutGlyphs('⌘A\n~~~\n⌘B\n~~~\n⌘C', false)).toBe('Ctrl+A\n~~~\n⌘B\n~~~\nCtrl+C')
        expect(translateShortcutGlyphs('⌘A ``⌘B`` ⌘C', false)).toBe('Ctrl+A ``⌘B`` Ctrl+C')
        // A line with four spaces that continues a paragraph is text, not an indented block.
        expect(translateShortcutGlyphs('Press\n    ⌘S', false)).toBe('Press\n    Ctrl+S')
        // A tilde line does not close a backtick fence.
        expect(translateShortcutGlyphs('```\n~~~\n⌘B\n```\n⌘C', false)).toBe('```\n~~~\n⌘B\n```\nCtrl+C')
    })

    test('K8 platforms', () => {
        expect(isApplePlatform('ios', null)).toBe(true)
        expect(isApplePlatform('macos', null)).toBe(true)
        expect(isApplePlatform('web', 'Mozilla/5.0 (Macintosh; Intel Mac OS X)')).toBe(true)
        expect(isApplePlatform('android', null)).toBe(false)
        expect(isApplePlatform('web', 'X11; Linux')).toBe(false)
        expect(isApplePlatform('web', null)).toBe(false)
    })
})

describe('types', () => {
    test('K9 a nav can be null: tsc proves it both ways', () => {
        // @ts-expect-error `nav` is `PackageNav | null`
        const bare = list[0]!.nav.label
        const checked = list[0]!.nav?.label
        expect(bare).toBe(checked)
    })

    test('the build identity has the shape of build.json and is read-only', () => {
        const identity: BuildIdentity = {
            app: { commit: 'a'.repeat(40), builtAt: 1_700_000_000_000 },
            server: { version: '0.1.0' },
            packages: { notes: { version: '1.0.0', commit: null } },
        }
        // @ts-expect-error a field of the identity is read-only
        identity.app.commit = null
        // @ts-expect-error the index signature of the packages is read-only
        identity.packages.mail = { version: '2.0.0', commit: null }
        expect(identity.packages.notes?.commit).toBe(null)
    })
})
