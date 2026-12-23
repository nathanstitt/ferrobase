#!/usr/bin/env node
// The Nitro version rule. An app gets its Nitro (react-native-nitro-modules) from One. So the Nitro of
// @ferrobase/native, of its code generator and of the app must be the same version, and the app must have one copy.
//
// Usage: node native/scripts/check-nitro.mjs --app <app dir> [--native <native dir>]
// Exit 0 and no output when the rule holds. Exit 1 with one line for each problem when it does not. Exit 2 on bad usage.
import { existsSync, readdirSync, readFileSync, realpathSync, statSync } from 'node:fs'
import { dirname, join, parse, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const NITRO = 'react-native-nitro-modules'
const NITROGEN = 'nitrogen'

// Returns the problems as text lines. An empty list means that the rule holds.
export function checkNitro({ nativeDir, appDir }) {
    const native = resolve(nativeDir)
    const app = resolve(appDir)
    const problems = []
    const versions = []

    versions.push(manifestVersion(join(native, 'package.json'), 'peerDependencies', NITRO, problems))
    const codegenManifest = join(native, 'codegen', 'package.json')
    versions.push(manifestVersion(codegenManifest, 'devDependencies', NITROGEN, problems))
    versions.push(manifestVersion(codegenManifest, 'devDependencies', NITRO, problems))
    versions.push(...lockVersions(join(native, 'codegen', 'pnpm-lock.yaml'), problems))

    const oneDir = findPackageDir(app, 'one')
    if (oneDir === undefined) {
        problems.push(`${app}: no installed package "one" (node_modules/one) in the app or above it`)
    } else {
        versions.push(manifestVersion(join(oneDir, 'package.json'), 'dependencies', NITRO, problems))
        // Find Nitro as the native build does: from the real directory of One, upward.
        const oneReal = realpathSync(oneDir)
        const nitroDir = findPackageDir(oneReal, NITRO)
        if (nitroDir === undefined) {
            problems.push(`${oneReal}: no installed package "${NITRO}" from One upward`)
        } else {
            versions.push(manifestVersion(join(nitroDir, 'package.json'), undefined, 'version', problems))
        }
    }

    const found = versions.filter((v) => v !== undefined)
    if (new Set(found.map((v) => v.version)).size > 1) {
        problems.push('The Nitro versions are not all the same:')
        for (const v of found) {
            problems.push(`  ${v.file}: ${v.key} ${v.version}`)
        }
    }

    const copies = appCopies(app, native)
    if (copies.length > 1) {
        problems.push(`The app tree has ${copies.length} copies of ${NITRO}. It must have one:`)
        for (const copy of copies) {
            problems.push(`  ${copy}`)
        }
    }

    // The native resolver looks upward from the real path of the importer first, so native/node_modules would win.
    const nativeModules = join(native, 'node_modules')
    if (existsSync(nativeModules)) {
        problems.push(`${nativeModules}: remove it. The Nitro tools and types are in codegen/ only`)
    }
    for (const copy of nativeCopies(native)) {
        problems.push(`${copy}: a copy of ${NITRO} under native/ outside codegen/`)
    }

    return problems
}

// Reads one version from a package.json. With no section, the key is a top-level field ("version").
function manifestVersion(file, section, key, problems) {
    const manifest = readJson(file, problems)
    if (manifest === undefined) {
        return undefined
    }
    const value = section === undefined ? manifest[key] : manifest[section]?.[key]
    if (typeof value !== 'string') {
        problems.push(`${file}: no ${section === undefined ? '' : `${section} `}"${key}"`)
        return undefined
    }
    return { file, key: section === undefined ? `${NITRO} version` : `${section} ${key}`, version: value }
}

function readJson(file, problems) {
    const text = readText(file, problems)
    if (text === undefined) {
        return undefined
    }
    try {
        return JSON.parse(text)
    } catch (error) {
        problems.push(`${file}: not valid JSON (${error.message})`)
        return undefined
    }
}

function readText(file, problems) {
    try {
        return readFileSync(file, 'utf8')
    } catch (error) {
        problems.push(`${file}: cannot read the file (${error.code})`)
        return undefined
    }
}

// Reads the nitrogen and Nitro versions of a pnpm v9 lockfile: the root importer, and each package and snapshot key.
// A peer suffix ("0.37.1(react-native@…)") is not part of the version.
function lockVersions(file, problems) {
    const text = readText(file, problems)
    if (text === undefined) {
        return []
    }
    const versions = []
    const importer = new Map()
    let section = ''
    let inRoot = false
    let inDeps = false
    let name = ''
    for (const line of text.split('\n')) {
        const top = /^(\S[^:]*):/.exec(line)
        if (top) {
            section = top[1]
            inRoot = false
            inDeps = false
            continue
        }
        if (section === 'importers') {
            const importerKey = /^ {2}(\S.*):$/.exec(line)
            const depsKey = /^ {4}(\S+):$/.exec(line)
            const depName = /^ {6}(\S+):$/.exec(line)
            const depVersion = /^ {8}version: (\S+)$/.exec(line)
            if (importerKey) {
                inRoot = importerKey[1] === '.'
                inDeps = false
            } else if (depsKey) {
                inDeps = inRoot && /^(dev|optional)?[dD]ependencies$/.test(depsKey[1])
            } else if (depName) {
                name = depName[1]
            } else if (inDeps && depVersion && (name === NITRO || name === NITROGEN)) {
                importer.set(name, depVersion[1].replace(/\(.*$/, ''))
            }
        } else if (section === 'packages' || section === 'snapshots') {
            const key = /^ {2}'?([^@'\s]+)@([^('\s:]+)/.exec(line)
            if (key && (key[1] === NITRO || key[1] === NITROGEN)) {
                versions.push({ file, key: `${section} ${key[1]}`, version: key[2] })
            }
        }
    }
    for (const dep of [NITROGEN, NITRO]) {
        const version = importer.get(dep)
        if (version === undefined) {
            problems.push(`${file}: the root importer has no "${dep}"`)
        } else {
            versions.push({ file, key: `importer ${dep}`, version })
        }
    }
    return versions
}

// Node's package lookup: <dir>/node_modules/<name>, then the same in each ancestor of dir.
function findPackageDir(startDir, name) {
    for (let dir = startDir; ; dir = dirname(dir)) {
        const candidate = join(dir, 'node_modules', name)
        if (existsSync(join(candidate, 'package.json'))) {
            return candidate
        }
        if (dir === parse(dir).root) {
            return undefined
        }
    }
}

// Each Nitro package directory (one for each real path) that the bundle of the app can reach. The native resolver
// looks upward from the real path of each importer, so the walk reads: the node_modules of the app and of each real
// ancestor, nested node_modules, scopes, the .pnpm store of pnpm, and for each link (a `link:` dependency or a
// workspace member) the node_modules of its real target and of each real ancestor of the target. The same for the
// real ancestors of native/ (native/node_modules itself is a separate problem).
function appCopies(app, native) {
    const walker = { copies: new Map(), modules: new Set(), ancestors: new Set() }
    walkUpward(walker, realOrSelf(app))
    walkUpward(walker, dirname(realOrSelf(native)))
    return [...walker.copies.values()].sort()
}

// Walks the node_modules of dir and of each of its ancestors. An ancestor that the walker read before had its own
// ancestors read too, so the walk stops there.
function walkUpward(walker, start) {
    for (let dir = start; !walker.ancestors.has(dir); dir = dirname(dir)) {
        walker.ancestors.add(dir)
        walkModules(walker, join(dir, 'node_modules'))
        if (dir === parse(dir).root) {
            break
        }
    }
}

// Walks one node_modules directory once (by its real path), so a link cycle ends.
function walkModules(walker, modules) {
    if (!isDirectory(modules)) {
        return
    }
    const real = realpathSync(modules)
    if (walker.modules.has(real)) {
        return
    }
    walker.modules.add(real)
    for (const entry of listDir(modules)) {
        const path = join(modules, entry.name)
        if (entry.name === '.pnpm' && entry.isDirectory()) {
            for (const stored of listDir(path)) {
                if (stored.isDirectory()) {
                    walkModules(walker, join(path, stored.name, 'node_modules'))
                }
            }
        } else if (entry.name.startsWith('@') && entry.isDirectory()) {
            for (const scoped of listDir(path)) {
                visitPackage(walker, join(path, scoped.name), scoped)
            }
        } else {
            visitPackage(walker, path, entry)
        }
    }
}

function visitPackage(walker, path, entry) {
    if (entry.name === NITRO) {
        if (existsSync(join(path, 'package.json'))) {
            const real = realpathSync(path)
            if (!walker.copies.has(real)) {
                walker.copies.set(real, path)
            }
        }
    } else if (entry.isDirectory()) {
        walkModules(walker, join(path, 'node_modules'))
    } else if (entry.isSymbolicLink() && isDirectory(path)) {
        const target = realpathSync(path)
        walkModules(walker, join(target, 'node_modules'))
        walkUpward(walker, dirname(target))
    }
}

function realOrSelf(path) {
    try {
        return realpathSync(path)
    } catch {
        return path
    }
}

// Each Nitro package directory below native/, but not below native/codegen/. It does not follow a link.
function nativeCopies(native) {
    const copies = []
    const walk = (dir) => {
        for (const entry of listDir(dir)) {
            const path = join(dir, entry.name)
            if (dir === native && entry.name === 'codegen') {
                continue
            }
            if (entry.name === NITRO && isDirectory(path)) {
                copies.push(path)
            } else if (entry.isDirectory()) {
                walk(path)
            }
        }
    }
    walk(native)
    return copies.sort()
}

function listDir(dir) {
    try {
        return readdirSync(dir, { withFileTypes: true })
    } catch (error) {
        if (error.code === 'ENOENT' || error.code === 'ENOTDIR') {
            return []
        }
        throw error
    }
}

function isDirectory(path) {
    try {
        return statSync(path).isDirectory()
    } catch {
        return false
    }
}

function parseArgs(argv) {
    const args = {}
    for (let i = 0; i < argv.length; i += 2) {
        const flag = argv[i]
        const value = argv[i + 1]
        if ((flag !== '--app' && flag !== '--native') || value === undefined) {
            return undefined
        }
        args[flag.slice(2)] = value
    }
    return args.app === undefined ? undefined : args
}

function main() {
    const args = parseArgs(process.argv.slice(2))
    if (args === undefined) {
        process.stderr.write('Usage: node native/scripts/check-nitro.mjs --app <app dir> [--native <native dir>]\n')
        process.exit(2)
    }
    const nativeDir = args.native ?? dirname(dirname(fileURLToPath(import.meta.url)))
    const problems = checkNitro({ nativeDir, appDir: args.app })
    if (problems.length > 0) {
        process.stderr.write(`check-nitro: the Nitro version rule fails.\n${problems.join('\n')}\n`)
        process.exit(1)
    }
}

if (process.argv[1] !== undefined && realpathSync(process.argv[1]) === fileURLToPath(import.meta.url)) {
    main()
}
