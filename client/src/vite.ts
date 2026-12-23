// `@ferrobase/client/vite`: a vite plugin for unit tests (spec 14.4.6, ruling 15 of plan package-imports). It gives a
// `?optional` import the value that the build gives it (spec 14.4.4): the namespace of the entry when the package is
// installed, `undefined` when it is not. Without it vite drops the unknown query and gives the default export of the
// file, which is wrong in silence.
//
// Presence comes only from the installed set that `ferrobase types` writes (`ferrobase-installed.json` at the app root),
// never from node_modules: a dev dependency with the npm name of an absent package is absent, as in the build.

import { readFileSync } from 'node:fs'
import { isAbsolute, join, resolve } from 'node:path'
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

interface InstalledSet {
    /** Each installed package with an npm name, by npm name. */
    installed: Map<string, string>
    /** The npm name of each package that an optional import may name, by package name. */
    optional: Map<string, string>
}

function isObject(value: unknown): value is Record<string, unknown> {
    return typeof value === 'object' && value !== null && !Array.isArray(value)
}

// The installed set of `file`: an error that names `ferrobase types` when it is absent or not of this format.
function readInstalledSet(file: string): InstalledSet {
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
    if (!isObject(json.installed) || !isObject(json.optional)) throw stale('has no installed or optional object')
    const installed = new Map<string, string>()
    for (const [npm, entry] of Object.entries(json.installed)) {
        if (!isObject(entry) || typeof entry.package !== 'string') throw stale(`has a bad entry for ${npm}`)
        installed.set(npm, entry.package)
    }
    const optional = new Map<string, string>()
    for (const [name, npm] of Object.entries(json.optional)) {
        if (typeof npm !== 'string') throw stale(`has a bad optional entry for ${name}`)
        optional.set(name, npm)
    }
    return { installed, optional }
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
 * entry when the package is installed, else `undefined`. An npm name that no `optionalPeers`/`peerSources` entry and
 * no `ferrobase.optionalPackages` entry declares is `package_import_unknown`, also when the package is installed.
 */
export function ferrobaseOptional(options: FerrobaseOptionalOptions = {}): Plugin {
    let set: InstalledSet | undefined
    return {
        name: 'ferrobase-optional',
        enforce: 'pre',
        configResolved(config) {
            const app = options.app === undefined ? config.root : resolve(config.root, options.app)
            set = readInstalledSet(join(app, INSTALLED_FILE))
        },
        async resolveId(source, importer) {
            if (!source.endsWith(QUERY)) return null
            if (set === undefined) return this.error(`${INSTALLED_FILE} was not read: run ferrobase types for this app`)
            const specifier = source.slice(0, -QUERY.length)
            const npm = npmName(specifier)
            const declared = [...set.optional].find(([, value]) => value === npm)
            if (npm === undefined || declared === undefined) {
                return this.error(
                    `package_import_unknown: ${importer ?? 'a module'} imports ${source}, but no optionalPeers with peerSources and no ferrobase.optionalPackages names ${npm ?? specifier}`
                )
            }
            // An installed package of another name than the declared one is not the declared package (fail closed).
            if (set.installed.get(npm) !== declared[0]) return ABSENT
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
