/// <reference path="./packages.d.ts" />
import type { ClientPackageEntry, HelpModule, PackageHelpTopic, PackageSettingsScreen } from 'ferrobase:packages'
import type { TokenSource } from './connection.ts'

// Pure helpers over the list of `ferrobase:packages`: no React, no React Native, and no read of the module itself. The
// shell passes the list, so a test passes a literal one.

export interface NavigationEntry {
    readonly package: string
    readonly label: string
    readonly icon: string
    readonly href: string | null
}

// Code-unit order, not locale order: the same list gives the same order on each platform.
function compareText(a: string, b: string): number {
    return a < b ? -1 : a > b ? 1 : 0
}

/** The navigation entries, by `nav.order`, then `label`, then `name` (ruling 12). */
export function navigation(packages: readonly ClientPackageEntry[]): NavigationEntry[] {
    const entries: { entry: NavigationEntry; order: number }[] = []
    for (const { name, mount, nav } of packages) {
        if (nav !== null) entries.push({ entry: { package: name, label: nav.label, icon: nav.icon, href: mount }, order: nav.order })
    }
    entries.sort((a, b) => a.order - b.order || compareText(a.entry.label, b.entry.label) || compareText(a.entry.package, b.entry.package))
    return entries.map(({ entry }) => entry)
}

/** Each help topic: the packages by name, and the topics of a package in the order of the build (ruling 12: by `order`,
 *  the topics with an order first and ascending, then by topic id). */
export function helpTopics(packages: readonly ClientPackageEntry[]): PackageHelpTopic[] {
    return [...packages].sort((a, b) => compareText(a.name, b.name)).flatMap(entry => entry.help)
}

/** The topic `<package>:<topic>`, or undefined. */
export function findHelpTopic(packages: readonly ClientPackageEntry[], id: string): PackageHelpTopic | undefined {
    return helpTopics(packages).find(topic => topic.id === id)
}

/** The settings screen `id` of the package `name`, or undefined. */
export function findSettingsScreen(
    packages: readonly ClientPackageEntry[],
    name: string,
    id: string
): PackageSettingsScreen | undefined {
    return packages.find(entry => entry.name === name)?.settings.find(screen => screen.id === id)
}

export interface HelpSearchResult {
    readonly topic: PackageHelpTopic
    readonly score: number
}

// The weights of tinycld's help search (fact T7). A word start is the start of the text or a character that is not a
// letter or a digit; the body has one weight, as a tie-break.
const TITLE_WORD_START = 100
const TITLE_SUBSTRING = 50
const TAG_WORD_START = 25
const TAG_SUBSTRING = 12
const SUMMARY_WORD_START = 20
const SUMMARY_SUBSTRING = 10
const BODY_SUBSTRING = 1

function hasWordStart(haystack: string, term: string): boolean {
    for (let at = haystack.indexOf(term); at >= 0; at = haystack.indexOf(term, at + 1)) {
        if (at === 0 || !/[a-z0-9]/i.test(haystack.charAt(at - 1))) return true
    }
    return false
}

function matchScore(haystack: string, term: string, wordStart: number, substring: number): number {
    if (!haystack.includes(term)) return 0
    return hasWordStart(haystack, term) ? wordStart : substring
}

const IMAGE_SYNTAX = /!\[([^\]]*)\]\([^)]*\)/g

function termScore(topic: PackageHelpTopic, body: string, term: string): number {
    const tags = topic.tags.map(tag => matchScore(tag.toLowerCase(), term, TAG_WORD_START, TAG_SUBSTRING))
    return (
        matchScore(topic.title.toLowerCase(), term, TITLE_WORD_START, TITLE_SUBSTRING) +
        Math.max(0, ...tags) +
        matchScore(topic.summary.toLowerCase(), term, SUMMARY_WORD_START, SUMMARY_SUBSTRING) +
        (body.includes(term) ? BODY_SUBSTRING : 0)
    )
}

/** Ruling 27: tinycld's ranking; `bodies` gives the loaded body of a topic by id. */
export function searchHelpTopics(
    topics: readonly PackageHelpTopic[],
    query: string,
    bodies: ReadonlyMap<string, string> = new Map()
): HelpSearchResult[] {
    const terms = query.trim().toLowerCase().split(/\s+/).filter(Boolean)
    if (terms.length === 0) return topics.map(topic => ({ topic, score: 0 }))
    const results: HelpSearchResult[] = []
    for (const topic of topics) {
        // An image contributes its alt text to the search, never its path.
        const body = (bodies.get(topic.id) ?? '').replace(IMAGE_SYNTAX, '$1').toLowerCase()
        const scores = terms.map(term => termScore(topic, body, term))
        if (scores.every(score => score > 0)) results.push({ topic, score: scores.reduce((sum, score) => sum + score, 0) })
    }
    return results.sort((a, b) => b.score - a.score || a.topic.title.localeCompare(b.topic.title, undefined, { sensitivity: 'base' }))
}

const HELP_SCHEME = 'help://'

/** The topic id of a `help://<package>:<topic>` URL, or null (ruling 22). */
export function helpLinkTarget(href: string): string | null {
    if (!href.startsWith(HELP_SCHEME)) return null
    const id = href.slice(HELP_SCHEME.length)
    const colon = id.indexOf(':')
    return colon > 0 && colon < id.length - 1 ? id : null
}

/** The answer of `GET /api/packages/help-values` (ruling 28). */
export interface HelpValues {
    readonly tokens: Readonly<Record<string, string | null>>
    readonly conditions: Readonly<Record<string, boolean>>
}

function isRecord(value: unknown): value is Record<string, unknown> {
    return typeof value === 'object' && value !== null && !Array.isArray(value)
}

/** The valid entries of an answer; the rest is dropped, so a wrong answer cannot give a token a wrong type. */
function parseHelpValues(json: unknown): HelpValues {
    const tokens: Record<string, string | null> = {}
    const conditions: Record<string, boolean> = {}
    if (isRecord(json)) {
        for (const [key, value] of Object.entries(isRecord(json.tokens) ? json.tokens : {})) {
            if (typeof value === 'string' || value === null) tokens[key] = value
        }
        for (const [key, value] of Object.entries(isRecord(json.conditions) ? json.conditions : {})) {
            if (typeof value === 'boolean') conditions[key] = value
        }
    }
    return { tokens, conditions }
}

/** Gets the help values of the server at `baseUrl` with the bearer token of `auth('connect')` (ruling 57); a failure
 *  gives empty maps. */
export async function fetchHelpValues(baseUrl: string, auth: TokenSource, fetcher: typeof fetch = fetch): Promise<HelpValues> {
    // The values only fill tokens and hide topics; the help works without them (ruling 23 gives each token a fallback).
    return (await requestHelpValues(baseUrl, auth, fetcher)) ?? parseHelpValues(null)
}

/** The help values, or null when the server did not give them (no token, an error status, a network error). */
async function requestHelpValues(baseUrl: string, auth: TokenSource, fetcher: typeof fetch): Promise<HelpValues | null> {
    try {
        const token = await auth('connect')
        if (token === null) return null
        const response = await fetcher(`${baseUrl.replace(/\/+$/, '')}/api/packages/help-values`, {
            headers: { authorization: `Bearer ${token}` },
        })
        return response.ok ? parseHelpValues(await response.json()) : null
    } catch {
        return null
    }
}

/** The help values of one signed-in user, asked when a page first needs them. */
export interface HelpValuesLoader {
    /** The values: the same promise until a retry after a failure. */
    load(): Promise<HelpValues>
    /** Asks again at the next `load` when the last answer failed. */
    retry(): void
}

/**
 * A {@link HelpValuesLoader} of the server at `baseUrl`. An answer is kept for the session. A failure fails open: the
 * help shows with empty values (each token its fallback, each topic shown), and the failure is kept only until the
 * next `retry`, so that a server that comes back gives its values to the next page that loads them. A failure is not
 * asked again at once: a page that reads the values with `use` renders again after the answer, and it must get the
 * same promise.
 */
export function helpValuesLoader(baseUrl: string, auth: TokenSource, fetcher: typeof fetch = fetch): HelpValuesLoader {
    let values: Promise<HelpValues> | null = null
    let failed = false
    return {
        load() {
            if (values === null) {
                failed = false
                values = requestHelpValues(baseUrl, auth, fetcher).then(answer => {
                    failed = answer === null
                    return answer ?? parseHelpValues(null)
                })
            }
            return values
        },
        retry() {
            if (failed) values = null
        },
    }
}

const SERVER_HOST = 'server-host'
const TOKEN = /\{\{([a-z][a-z0-9-]{0,31})\}\}/g

/** Ruling 23: `{{server-host}}` and each declared token in the whole body; a token with no value gives `your-<token>`
 *  (`your-ferrobase-hostname` for `server-host`). */
export function substituteHelpTokens(body: string, values: { serverHost: string | null; tokens: HelpValues['tokens'] }): string {
    return body.replace(TOKEN, (match, name: string) => {
        if (name === SERVER_HOST) return values.serverHost || 'your-ferrobase-hostname'
        return Object.hasOwn(values.tokens, name) && values.tokens[name] ? values.tokens[name] : `your-${name}`
    })
}

/** Ruling 29: the topics whose `hiddenWhen` is not true in `conditions` (an absent condition shows the topic). */
export function visibleHelpTopics(topics: readonly PackageHelpTopic[], conditions: HelpValues['conditions']): PackageHelpTopic[] {
    return topics.filter(topic => {
        if (topic.hiddenWhen === null) return true
        const negated = topic.hiddenWhen.startsWith('!')
        const key = negated ? topic.hiddenWhen.slice(1) : topic.hiddenWhen
        return !Object.hasOwn(conditions, key) || conditions[key] === negated
    })
}

/** The data URI of one empty pixel: the image of a ref that names no image (fact T5). */
export const EMPTY_IMAGE_URI = 'data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7'

const SCHEME_OR_ROOT = /^([a-z][a-z0-9+.-]*:|\/)/i

/** Ruling 24: the asset of a relative ref (`./` removed; the dark twin for `dark` when it exists), the ref itself for a URL
 *  with a scheme or a leading `/`, and `EMPTY_IMAGE_URI` for a ref with `..` or no image. */
export function resolveHelpImage(images: HelpModule['images'], ref: string, theme: 'light' | 'dark'): string | number {
    if (SCHEME_OR_ROOT.test(ref)) return ref
    const key = ref.replace(/^(\.\/)+/, '')
    if (key.split('/').includes('..')) return EMPTY_IMAGE_URI
    const dark = key.replace(/(\.[^./]+)$/, '.dark$1')
    const asset = theme === 'dark' && Object.hasOwn(images, dark) ? images[dark] : Object.hasOwn(images, key) ? images[key] : undefined
    return asset ?? EMPTY_IMAGE_URI
}

// tinycld translates text tokens only, so each form of Markdown code keeps its glyph: a fenced block (``` or ~~~, also
// one that the text never closes), an indented block (four spaces or a tab after a blank line), and an inline code span
// (a run of backticks closed by a run of the same length).
const FENCE_OPEN = /^ {0,3}(`{3,}|~{3,})/
const FENCE_CLOSE = /^ {0,3}(`{3,}|~{3,})[ \t]*$/
const INDENTED = /^( {4}|\t)/
const INLINE_CODE = /(?<!`)(`+)(?!`)[\s\S]*?(?<!`)\1(?!`)/g
const GLYPHS: Readonly<Record<string, string>> = { '⌘': 'Ctrl', '⇧': 'Shift', '⌥': 'Alt' }

/** A glyph becomes its name, with `+` before a key that follows it: `⌘⇧S` → `Ctrl+Shift+S`. */
function translateGlyphs(text: string): string {
    return text.replace(/[⌘⇧⌥](?=(\S)?)/g, (glyph, next: string | undefined) => (GLYPHS[glyph] ?? glyph) + (next === undefined ? '' : '+'))
}

/** `text` (no block code) with the glyphs translated outside its inline code spans. */
function translateText(text: string): string {
    let out = ''
    let from = 0
    for (const code of text.matchAll(INLINE_CODE)) {
        out += translateGlyphs(text.slice(from, code.index)) + code[0]
        from = code.index + code[0].length
    }
    return out + translateGlyphs(text.slice(from))
}

/** Ruling 25: `⌘`, `⇧`, `⌥` → `Ctrl`, `Shift`, `Alt` (with `+` before a key) when `apple` is false, outside each form of
 *  Markdown code. */
export function translateShortcutGlyphs(markdown: string, apple: boolean): string {
    if (apple) return markdown
    let out = ''
    let text = ''
    // The fence that is open: its character and its length.
    let fence: string | null = null
    let previousBlank = true
    let previousIndented = false
    for (const line of markdown.split(/(?<=\n)/)) {
        const content = line.replace(/\r?\n$/, '')
        if (fence !== null) {
            out += line
            const close = FENCE_CLOSE.exec(content)?.[1]
            if (close !== undefined && close[0] === fence[0] && close.length >= fence.length) fence = null
            continue
        }
        const blank = content.trim() === ''
        const open = FENCE_OPEN.exec(content)?.[1]
        const indented: boolean = !blank && INDENTED.test(content) && (previousBlank || previousIndented)
        if (open !== undefined || indented) {
            out += translateText(text) + line
            text = ''
            fence = open ?? null
        } else {
            text += line
        }
        previousIndented = indented || (previousIndented && blank)
        previousBlank = blank
    }
    return out + translateText(text)
}

/** Ruling 25: `ios`, `macos`, and `web` with `Mac|iPhone|iPad|iPod` in the user agent. */
export function isApplePlatform(os: string, userAgent: string | null): boolean {
    if (os === 'ios' || os === 'macos') return true
    return os === 'web' && userAgent !== null && /Mac|iPhone|iPad|iPod/.test(userAgent)
}
