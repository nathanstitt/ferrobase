#!/usr/bin/env node
// The generator of a native module, and the check of the committed nitrogen output.
//
// Usage (paths are relative to the root of the repository):
//   pnpm --dir native run new-module <Name> [--package <dir>] [--app <dir>]
//   pnpm --dir native run new-module --regenerate [--package <dir>] [--app <dir>]
//   pnpm --dir native run new-module --check [--package <dir>]
//
// <Name> writes the spec, the Kotlin and Swift stubs, the nitro.json autolinking entry, the getter in src/index.ts, a
// client stub pair with its exports entry, a fixture page and a Maestro flow stub, and runs nitrogen. It runs the
// Nitro version rule (check-nitro.mjs) first, against the app (default e2e-native/fixture). It writes nothing when a
// step fails.
// --regenerate writes nitrogen/generated again after a change of a spec. It runs the Nitro version rule first.
// --check runs nitrogen into a private temporary directory and compares the result with nitrogen/generated. Exit 1
// names each file that differs, is missing or is extra.
//
// nitrogen reads ./nitro.json and resolves react-native-nitro-modules from the specs upward. native/node_modules must
// not exist, so each run is in a private stage: nitro.json, a copy of src/, and node_modules as a link to
// native/codegen/node_modules.
import { spawnSync } from 'node:child_process'
import {
    cpSync,
    existsSync,
    mkdirSync,
    mkdtempSync,
    readdirSync,
    readFileSync,
    realpathSync,
    renameSync,
    rmSync,
    symlinkSync,
    writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join, relative, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

import { checkNitro } from './check-nitro.mjs'

const REPO = dirname(dirname(dirname(fileURLToPath(import.meta.url))))
const NAME_RULE = /^[A-Z][A-Za-z0-9]{1,39}$/
// Names that the spec would shadow (TypeScript and Nitro types). The prefix Hybrid is reserved too: nitrogen gives
// it to the spec classes.
const RESERVED = new Set([
    'AnyMap',
    'Array',
    'ArrayBuffer',
    'Boolean',
    'Date',
    'Error',
    'Function',
    'Map',
    'NitroModules',
    'Number',
    'Object',
    'Promise',
    'Record',
    'Set',
    'String',
    'Symbol',
])
const API_VERSION = '1'

// Writes a new module. Returns the paths that it wrote. Throws an Error with a message for the user on each refusal.
export function newModule({
    name,
    repoDir = REPO,
    packageDir,
    appDir,
    check = defaultCheck,
    runNitrogen = runRealNitrogen,
}) {
    const repo = resolve(repoDir)
    const pkg = packageDir === undefined ? join(repo, 'native') : resolve(repo, packageDir)
    const app = appDir === undefined ? join(repo, 'e2e-native', 'fixture') : resolve(repo, appDir)

    if (typeof name !== 'string' || !NAME_RULE.test(name)) {
        throw new Error(
            `${JSON.stringify(name)}: a module name is PascalCase ASCII, 2-40 characters (letters and digits), and starts with a capital letter`
        )
    }
    if (RESERVED.has(name) || name.startsWith('Hybrid')) {
        throw new Error(`${name} is a reserved name. Use a different name`)
    }

    const plan = planModule({ name, repo, pkg })
    const exists = plan.exists.find((path) => path !== undefined)
    if (exists !== undefined) {
        throw new Error(`${name} exists: ${exists}`)
    }

    const problems = check({ nativeDir: pkg, appDir: app })
    if (problems.length > 0) {
        throw new Error(`check-nitro: the Nitro version rule fails.\n${problems.join('\n')}`)
    }

    // nitrogen runs on the new state before any write, so a nitrogen error leaves the tree as it was.
    const work = privateTempdir()
    try {
        const out = generateInStage({ work, pkg, nativeDir: join(repo, 'native'), extra: plan.files, runNitrogen })
        for (const [path, text] of plan.files) {
            mkdirSync(dirname(path), { recursive: true })
            writeFileSync(path, text)
        }
        replaceGenerated(join(pkg, 'nitrogen', 'generated'), out)
    } finally {
        rmSync(work, { recursive: true, force: true })
    }
    return [...plan.files.keys()]
}

// Writes nitrogen/generated again from the specs, after a change of a spec. It runs the Nitro version rule first. It
// writes nothing when a step fails.
export function regenerate({ repoDir = REPO, packageDir, appDir, check = defaultCheck, runNitrogen = runRealNitrogen }) {
    const repo = resolve(repoDir)
    const pkg = packageDir === undefined ? join(repo, 'native') : resolve(repo, packageDir)
    const app = appDir === undefined ? join(repo, 'e2e-native', 'fixture') : resolve(repo, appDir)
    const problems = check({ nativeDir: pkg, appDir: app })
    if (problems.length > 0) {
        throw new Error(`check-nitro: the Nitro version rule fails.\n${problems.join('\n')}`)
    }
    const work = privateTempdir()
    try {
        const out = generateInStage({ work, pkg, nativeDir: join(repo, 'native'), extra: new Map(), runNitrogen })
        replaceGenerated(join(pkg, 'nitrogen', 'generated'), out)
    } finally {
        rmSync(work, { recursive: true, force: true })
    }
}

// Compares a fresh nitrogen run with nitrogen/generated. Returns the problems as text lines; an empty list means
// that they are the same.
export function checkGenerated({ repoDir = REPO, packageDir, runNitrogen = runRealNitrogen }) {
    const repo = resolve(repoDir)
    const pkg = packageDir === undefined ? join(repo, 'native') : resolve(repo, packageDir)
    const committed = join(pkg, 'nitrogen', 'generated')
    const work = privateTempdir()
    try {
        const out = generateInStage({ work, pkg, nativeDir: join(repo, 'native'), extra: new Map(), runNitrogen })
        const fresh = listFiles(out)
        const old = listFiles(committed)
        const problems = []
        for (const path of [...new Set([...fresh, ...old])].sort()) {
            const shown = join(committed, path)
            if (!old.has(path)) {
                problems.push(`${shown}: missing (nitrogen writes it)`)
            } else if (!fresh.has(path)) {
                problems.push(`${shown}: extra (nitrogen does not write it)`)
            } else if (!readFileSync(join(out, path)).equals(readFileSync(shown))) {
                problems.push(`${shown}: differs from the nitrogen output`)
            }
        }
        return problems
    } finally {
        rmSync(work, { recursive: true, force: true })
    }
}

// The files of a new module (path → text) and, for each sign that the module exists, its path.
function planModule({ name, repo, pkg }) {
    const nitroPath = join(pkg, 'nitro.json')
    const nitro = JSON.parse(readFileSync(nitroPath, 'utf8'))
    const indexPath = join(pkg, 'src', 'index.ts')
    const index = readFileSync(indexPath, 'utf8')
    const clientPath = join(repo, 'client', 'package.json')
    const client = JSON.parse(readFileSync(clientPath, 'utf8'))
    const nativePackage = JSON.parse(readFileSync(join(pkg, 'package.json'), 'utf8')).name

    const kebab = name
        .replace(/([A-Z]+)([A-Z][a-z])/g, '$1-$2')
        .replace(/([a-z0-9])([A-Z])/g, '$1-$2')
        .toLowerCase()
    const camel = name[0].toLowerCase() + name.slice(1)
    const kotlinPackage = ['com', 'margelo', 'nitro', ...nitro.android.androidNamespace].join('.')
    const values = { Name: name, kebab, camel, kotlinPackage, nativePackage, apiVersion: API_VERSION }
    const fill = (template) => render(join(repo, 'tools', 'native-module-templates', template), values)
    const kotlinDir = join(pkg, 'android', 'src', 'main', 'java', ...kotlinPackage.split('.'), name)

    const created = new Map([
        [join(pkg, 'src', 'specs', `${name}.nitro.ts`), fill('spec.nitro.ts.tmpl')],
        [join(kotlinDir, `Hybrid${name}.kt`), fill('Hybrid.kt.tmpl')],
        [join(pkg, 'ios', name, `Hybrid${name}.swift`), fill('Hybrid.swift.tmpl')],
        [join(repo, 'client', 'src', `${kebab}.ts`), fill('client.ts.tmpl')],
        [join(repo, 'client', 'src', `${kebab}.native.ts`), fill('client.native.ts.tmpl')],
        [join(repo, 'e2e-native', 'fixture', 'app', `${kebab}.tsx`), fill('fixture-page.tsx.tmpl')],
        [join(repo, 'e2e-native', 'maestro', `${kebab}.yaml`), fill('flow.yaml.tmpl')],
    ])
    const exportKey = `./${kebab}`
    const exists = [
        ...[...created.keys()].map((path) => (existsSync(path) ? path : undefined)),
        nitro.autolinking?.[name] === undefined ? undefined : `${nitroPath} (autolinking.${name})`,
        client.exports?.[exportKey] === undefined ? undefined : `${clientPath} (exports["${exportKey}"])`,
        index.includes(`get${name}(`) ? `${indexPath} (get${name})` : undefined,
    ]

    const implementation = { implementationClassName: `Hybrid${name}` }
    nitro.autolinking = {
        ...nitro.autolinking,
        [name]: { ios: { language: 'swift', ...implementation }, android: { language: 'kotlin', ...implementation } },
    }
    client.exports = {
        ...client.exports,
        [exportKey]: { 'react-native': `./src/${kebab}.native.ts`, default: `./src/${kebab}.ts` },
    }
    const files = new Map(created)
    files.set(nitroPath, jsonText(nitro))
    files.set(clientPath, jsonText(client))
    const tsconfigPath = join(repo, 'client', 'tsconfig.json')
    files.set(tsconfigPath, addExclude(readFileSync(tsconfigPath, 'utf8'), `src/${kebab}.native.ts`, tsconfigPath))
    files.set(indexPath, addGetter(index, name, fill('getter.ts.tmpl')))
    return { files, exists }
}

function render(templatePath, values) {
    return readFileSync(templatePath, 'utf8').replace(/\{\{(\w+)\}\}/g, (_, key) => {
        if (!Object.hasOwn(values, key)) {
            throw new Error(`${templatePath}: no value for {{${key}}}`)
        }
        return values[key]
    })
}

function jsonText(value) {
    return `${JSON.stringify(value, null, 4)}\n`
}

// Adds a path to the "exclude" list of the client tsconfig.json. The client has no @ferrobase/native dependency, so
// its tsc cannot check the native file (as src/updates.native.ts). The file has comments, so this is a text edit.
function addExclude(tsconfig, path, shown) {
    const list = /("exclude"\s*:\s*\[)([^\]]*)\]/
    const match = tsconfig.match(list)
    if (match === null) {
        throw new Error(`${shown}: no "exclude" list. Add one ("exclude": [])`)
    }
    const items = match[2].trim()
    const entry = JSON.stringify(path)
    return tsconfig.replace(list, `$1${items === '' ? entry : `${match[2].replace(/\s+$/, '')}, ${entry}`}]`)
}

// Adds the imports of a module after the last import (or after the first comment lines) of src/index.ts, and its
// getter at the end. The empty module (`export {}`) of a package with no module is removed.
function addGetter(index, name, getter) {
    const lines = index
        .replace(/\n+$/, '')
        .split('\n')
        .filter((line) => line !== 'export {}')
    const imports = [`import type { ${name} } from './specs/${name}.nitro.ts'`]
    const nitroImport = "import { NitroModules } from 'react-native-nitro-modules'"
    if (!lines.includes(nitroImport)) {
        imports.unshift(nitroImport)
    }
    let at = lines.findLastIndex((line) => line.startsWith('import '))
    if (at === -1) {
        const firstCode = lines.findIndex((line) => !line.startsWith('//'))
        at = firstCode === -1 ? lines.length - 1 : firstCode - 1
    }
    lines.splice(at + 1, 0, ...imports)
    return `${lines.join('\n')}\n${getter}`
}

// Runs nitrogen in a stage below work: nitro.json, a copy of src/ (with the files of a new module), and a link to
// the installed nitrogen packages. Returns the output directory; it does not exist when there is no spec.
function generateInStage({ work, pkg, nativeDir, extra, runNitrogen }) {
    const stage = join(work, 'stage')
    const out = join(work, 'out')
    mkdirSync(stage, { mode: 0o700 })
    cpSync(join(pkg, 'src'), join(stage, 'src'), {
        recursive: true,
        filter: (path) => !relative(pkg, path).split('/').includes('node_modules'),
    })
    writeFileSync(join(stage, 'nitro.json'), readFileSync(join(pkg, 'nitro.json')))
    for (const [path, text] of extra) {
        const inPackage = relative(pkg, path)
        if (inPackage === 'nitro.json' || inPackage.startsWith('src/')) {
            mkdirSync(dirname(join(stage, inPackage)), { recursive: true })
            writeFileSync(join(stage, inPackage), text)
        }
    }
    const modules = join(nativeDir, 'codegen', 'node_modules')
    symlinkSync(modules, join(stage, 'node_modules'))
    if ([...listFiles(join(stage, 'src'))].some((path) => path.endsWith('.nitro.ts'))) {
        runNitrogen({ stageDir: stage, outDir: out, nitrogenBin: join(modules, '.bin', 'nitrogen') })
    }
    return out
}

// The default runner. nitrogen 0.37.1 exits 0 after some errors (a file with no spec, a failed .gitattributes), so
// a line with its error mark fails the run too.
function runRealNitrogen({ stageDir, outDir, nitrogenBin }) {
    if (!existsSync(nitrogenBin)) {
        throw new Error(
            `${nitrogenBin} does not exist. Do this command first: cd native/codegen && pnpm install --frozen-lockfile`
        )
    }
    const result = spawnSync(nitrogenBin, ['src', '--out', outDir], { cwd: stageDir, encoding: 'utf8' })
    const output = `${result.stdout ?? ''}${result.stderr ?? ''}`
    if (result.error !== undefined || result.status !== 0 || output.includes('❌')) {
        throw new Error(`nitrogen failed (exit ${result.status ?? result.error?.message}):\n${output}`)
    }
}

// The real Nitro version rule. It needs the installed packages of the app.
function defaultCheck({ nativeDir, appDir }) {
    const modules = join(appDir, 'node_modules')
    if (!existsSync(modules)) {
        return [`${modules} does not exist. Do this command first: cd ${appDir} && pnpm install --frozen-lockfile`]
    }
    return checkNitro({ nativeDir, appDir })
}

// Puts the new output in place of nitrogen/generated: a copy next to it, then a rename.
function replaceGenerated(generated, out) {
    const part = `${generated}.part`
    rmSync(part, { recursive: true, force: true })
    if (existsSync(out)) {
        cpSync(out, part, { recursive: true })
    }
    rmSync(generated, { recursive: true, force: true })
    if (existsSync(part)) {
        renameSync(part, generated)
    }
}

// The paths (relative to dir) of the files below dir. An absent dir has none.
function listFiles(dir) {
    const files = new Set()
    if (!existsSync(dir)) {
        return files
    }
    for (const entry of readdirSync(dir, { recursive: true, withFileTypes: true })) {
        if (!entry.isDirectory()) {
            files.add(relative(dir, join(entry.parentPath, entry.name)))
        }
    }
    return files
}

function privateTempdir() {
    // mkdtemp makes the directory with mode 0700.
    return mkdtempSync(join(tmpdir(), 'ferrobase-new-module-'))
}

// Returns { name }, { check: true } or { regenerate: true }, with package and app when given; undefined on bad usage.
export function parseArgs(argv) {
    const args = {}
    for (let i = 0; i < argv.length; i++) {
        const arg = argv[i]
        if (arg === '--check') {
            args.check = true
        } else if (arg === '--regenerate') {
            args.regenerate = true
        } else if (arg === '--package' || arg === '--app') {
            i += 1
            const value = argv[i]
            if (value === undefined || value.startsWith('--')) {
                return undefined
            }
            args[arg.slice(2)] = value
        } else if (!arg.startsWith('--') && args.name === undefined) {
            args.name = arg
        } else {
            return undefined
        }
    }
    let ok = args.name !== undefined
    if (args.check) {
        ok = args.name === undefined && args.app === undefined && !args.regenerate
    } else if (args.regenerate) {
        ok = args.name === undefined
    }
    return ok ? args : undefined
}

function main() {
    const args = parseArgs(process.argv.slice(2))
    if (args === undefined) {
        process.stderr.write(
            'Usage: pnpm --dir native run new-module <Name> [--package <dir>] [--app <dir>]\n' +
                '       pnpm --dir native run new-module --regenerate [--package <dir>] [--app <dir>]\n' +
                '       pnpm --dir native run new-module --check [--package <dir>]\n'
        )
        process.exit(2)
    }
    try {
        if (args.check) {
            const problems = checkGenerated({ packageDir: args.package })
            if (problems.length > 0) {
                process.stderr.write(
                    `new-module --check: nitrogen/generated is not the nitrogen output.\n${problems.join('\n')}\n`
                )
                process.exit(1)
            }
            return
        }
        if (args.regenerate) {
            regenerate({ packageDir: args.package, appDir: args.app })
            process.stdout.write('new-module: wrote nitrogen/generated\n')
            return
        }
        const written = newModule({ name: args.name, packageDir: args.package, appDir: args.app })
        const lines = written.map((path) => `  ${relative(REPO, path)}`)
        process.stdout.write(`new-module: wrote ${args.name}:\n${lines.join('\n')}\n`)
    } catch (error) {
        process.stderr.write(`new-module: ${error.message}\n`)
        process.exit(1)
    }
}

if (process.argv[1] !== undefined && realpathSync(process.argv[1]) === fileURLToPath(import.meta.url)) {
    main()
}
