// `@ferrobase/client/vite`: a vite plugin for unit tests (spec 14.4.6, ruling 15 of plan package-imports). It gives a
// `?optional` import the value that the build gives it (spec 14.4.4): the namespace of the entry when the package is
// installed, `undefined` when it is not. Without it vite drops the unknown query and gives the default export of the
// file, which is wrong in silence.
//
// Presence comes only from the installed set that `ferrobase types` writes (`ferrobase-installed.json` at the app root),
// never from node_modules: a dev dependency with the npm name of an absent package is absent, as in the build. The set
// has one scope for each package directory and one for the shell (`.`), each with the npm names that its files may
// import with `?optional` and their presence; an importer is judged by the deepest scope that holds it, as the build
// judges it by its own manifest.

import { existsSync, readFileSync, realpathSync } from 'node:fs'
import { isAbsolute, join, resolve, sep } from 'node:path'
import type { Plugin } from 'vite'

/** The installed set that `ferrobase types` writes at the app root. */
export const INSTALLED_FILE = 'ferrobase-installed.json'

/** The format of the installed set that this plugin reads. */
const FORMAT_VERSION = 1

const QUERY = '?optional'
const PREFIX = '\0ferrobase-optional:'
const ABSENT = `${PREFIX}absent`
// vite turns a missing optional peerDependency into a stub id, not a failed resolve.
const OPTIONAL_PEER_STUB = '__vite-optional-peer-dep'

export interface FerrobaseOptionalOptions {
    /** The app directory, absolute or relative to the vite `root`. Default: the vite `root`. */
    app?: string
}

/** One importer scope: its directories (as written and with links resolved) and the presence of each npm name. */
interface Scope {
    label: string
    dirs: string[]
    presence: Map<string, boolean>
}

function isObject(value: unknown): value is Record<string, unknown> {
    return typeof value === 'object' && value !== null && !Array.isArray(value)
}

// The directory `dir` as written and, when it exists, with its links resolved: vite gives an importer by its real path.
function directories(dir: string): string[] {
    if (!existsSync(dir)) return [dir]
    const real = realpathSync(dir)
    return real === dir ? [dir] : [dir, real]
}

// The scopes of the installed set of the app `app`, deepest first: an error that names `ferrobase types` when the file is
// absent or not of this format.
function readScopes(app: string): Scope[] {
    const file = join(app, INSTALLED_FILE)
    let text: string
    try {
        text = readFileSync(file, 'utf8')
    } catch (error) {
        throw new Error(`cannot read ${file} (${String(error)}): run ferrobase types for this app`)
    }
    let json: unknown
    try {
        json = JSON.parse(text)
    } catch (error) {
        throw new Error(`${file} is not JSON (${String(error)}): run ferrobase types for this app`)
    }
    const stale = (what: string) => new Error(`${file} ${what}: run ferrobase types for this app with this version of ferrobase`)
    if (!isObject(json)) throw stale('is not an object')
    if (json.formatVersion !== FORMAT_VERSION) throw stale(`has the format ${String(json.formatVersion)}, not ${FORMAT_VERSION}`)
    if (!isObject(json.scopes)) throw stale('has no scopes object')
    const scopes: Scope[] = []
    for (const [label, entries] of Object.entries(json.scopes)) {
        if (!isObject(entries)) throw stale(`has a bad scope ${label}`)
        const presence = new Map<string, boolean>()
        for (const [npm, present] of Object.entries(entries)) {
            if (typeof present !== 'boolean') throw stale(`has a bad entry ${npm} in the scope ${label}`)
            presence.set(npm, present)
        }
        scopes.push({ label, dirs: directories(resolve(app, label)), presence })
    }
    const depth = (scope: Scope) => Math.max(...scope.dirs.map((dir) => dir.length))
    return scopes.sort((a, b) => depth(b) - depth(a))
}

// The scope of the importer `importer` (an absolute file, maybe with a query): the deepest scope that holds it. An
// importer that no scope holds has none (fail closed); a module with no importer is judged as the shell.
function scopeOf(scopes: Scope[], importer: string | undefined): Scope | undefined {
    if (importer === undefined) return scopes.find((scope) => scope.label === '.')
    const file = importer.split('?')[0] ?? importer
    return scopes.find((scope) => scope.dirs.some((dir) => file.startsWith(dir.endsWith(sep) ? dir : dir + sep)))
}

// The npm name at the start of a bare specifier (`pkg`, `@scope/pkg`), or `undefined` for a path.
function npmName(specifier: string): string | undefined {
    if (specifier === '' || specifier.startsWith('.') || isAbsolute(specifier)) return undefined
    const parts = specifier.split('/')
    if (specifier.startsWith('@')) return parts.length >= 2 && parts[1] !== '' ? `${parts[0]}/${parts[1]}` : undefined
    return parts[0]
}

/**
 * The vite plugin that gives `import x from '<npm name>/<entry>?optional'` the value of the build: the namespace of the
 * entry when the package is installed, else `undefined`. An npm name that the importer's scope does not declare (its
 * package's `optionalPeers` with `peerSources`, or the shell's `ferrobase.optionalPackages`) is `package_import_unknown`,
 * also when the package is installed.
 */
export function ferrobaseOptional(options: FerrobaseOptionalOptions = {}): Plugin {
    let scopes: Scope[] | undefined
    return {
        name: 'ferrobase-optional',
        enforce: 'pre',
        configResolved(config) {
            scopes = readScopes(options.app === undefined ? config.root : resolve(config.root, options.app))
        },
        async resolveId(source, importer) {
            if (!source.endsWith(QUERY)) return null
            if (scopes === undefined) return this.error(`${INSTALLED_FILE} was not read: run ferrobase types for this app`)
            const specifier = source.slice(0, -QUERY.length)
            const npm = npmName(specifier)
            const scope = scopeOf(scopes, importer)
            const present = npm === undefined ? undefined : scope?.presence.get(npm)
            if (present === undefined) {
                const where = scope === undefined ? 'no scope of the installed set holds it' : `the scope ${scope.label} does not declare ${npm ?? specifier}`
                return this.error(
                    `package_import_unknown: ${importer ?? 'a module'} imports ${source}, but ${where} (optionalPeers with peerSources, or ferrobase.optionalPackages for the shell; then run ferrobase types)`
                )
            }
            if (!present) return ABSENT
            const found = await this.resolve(specifier, importer, { skipSelf: true })
            if (found === null || found.id.includes(OPTIONAL_PEER_STUB)) {
                return this.error(
                    `package_export_missing: ${importer ?? 'a module'} imports ${source}; ${npm} is installed, but vite cannot resolve ${specifier} (link the package in node_modules, or set resolve.tsconfigPaths with the tsconfig.ferrobase.json of ferrobase types)`
                )
            }
            return PREFIX + found.id
        },
        load(id) {
            if (!id.startsWith(PREFIX)) return null
            if (id === ABSENT) return 'export default undefined\n'
            return `import * as namespace from ${JSON.stringify(id.slice(PREFIX.length))}\nexport default namespace\n`
        },
    }
}
