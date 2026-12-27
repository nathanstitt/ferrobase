// Writes the stand-in app of the CI job `memory-standin`: an app of generated packages, shaped as a TinyCld app (a
// large package `core` and, with `--packages 2`, a typical package `extra`), each with collections, routes and much
// server code. The sizes are those of a fixture, not of TinyCld.
//
//     node generate.mjs <app directory> --packages <1 | 2>
import { mkdirSync, readdirSync, symlinkSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'

// Modules of server code and collections of each package. The module count of `core` sets the loaded size of a runtime
// (the log event `runtime_memory_loaded`) to about 8 MiB; change it when the engine counts the code differently.
const PACKAGES = [
    { name: 'core', modules: 145, collections: ['items', 'tags', 'folders', 'activity'] },
    // The size chosen for one typical TinyCld package: this adds about 1.5 MiB to the loaded size of a runtime
    // (measured on a Mac: 8,235 KiB to 9,735 KiB), so that its effect on the resident size is above the noise.
    { name: 'extra', modules: 30, collections: ['entries'] },
]
// The functions of one module.
const FUNCTIONS = 24

// One module: a field table and functions that check and shape a record. Each name and text differs between the
// modules, so that the engine cannot share them.
function moduleSource(pkg, index) {
    const id = `${pkg}_${index}`
    const functions = Array.from({ length: FUNCTIONS }, (_, n) => {
        const tag = `${id}_${n}`
        return `export function check_${tag}(input: Record<string, unknown>) {
    const errors: string[] = []
    const value = typeof input.field_${tag} === 'string' ? (input.field_${tag} as string).trim() : ''
    if (value.length === 0) errors.push('field_${tag} is required')
    if (value.length > ${100 + n}) errors.push('field_${tag} is too long')
    const shaped = { id: input.id, label_${tag}: value.toLowerCase(), order: ${index * FUNCTIONS + n} }
    return { ok: errors.length === 0, errors, shaped }
}
`
    })
    const rows = Array.from(
        { length: FUNCTIONS },
        (_, n) => `    { name: 'field_${id}_${n}', label: 'Field ${n} of module ${index} of ${pkg}', required: ${n % 2 === 0}, max: ${100 + n} },`
    )
    const checks = Array.from({ length: FUNCTIONS }, (_, n) => `check_${id}_${n}`)
    return `${functions.join('\n')}
export default {
    name: '${id}',
    fields: [
${rows.join('\n')}
    ],
    checks: [${checks.join(', ')}],
}
`
}

function manifestSource(pkg) {
    return `export default { name: '${pkg}', version: '1.0.0', description: 'Generated stand-in package ${pkg}', peerVersions: { ferrobase: '*' }, server: 'server/index.ts' }
`
}

function schemaSource(collections) {
    const entries = collections.map(
        (name) => `    ${name}: collection({
        fields: { title: text(), body: text() },
        rules: { read: () => and(), create: () => and(), update: () => and(), delete: () => and() },
    }),`
    )
    return `import { and, collection, defineSchema, text } from '@ferrobase/client/schema'

export default defineSchema({
${entries.join('\n')}
})
`
}

// The registry holds each module, so that the bundle keeps all of the code. The routes are public: the measure script
// calls them with no user.
function serverSource({ name, modules, collections }) {
    const indexes = Array.from({ length: modules }, (_, i) => i)
    const imports = indexes.map((i) => `import m${i} from './generated/m${i}'`)
    const routes = collections.map(
        (collection) => `routes.get('/${collection}', async (_request, ctx) => Response.json(await ctx.admin.db.find('${name}/${collection}', {})), {
    public: true,
})
routes.post(
    '/${collection}',
    async (request, ctx) => {
        const body: Record<string, unknown> = await request.json()
        const failed = registry.filter((module) => !module.checks[0]!(body).ok).length
        const row = await ctx.admin.db.create('${name}/${collection}', { title: String(body.title), body: String(failed) })
        return Response.json(row)
    },
    { public: true }
)
`
    )
    return `import { routes } from 'ferrobase:server'
${imports.join('\n')}

const registry = [${indexes.map((i) => `m${i}`).join(', ')}]

${routes.join('\n')}`
}

const [out, flag, count] = process.argv.slice(2)
if (!out || flag !== '--packages' || !['1', '2'].includes(count)) {
    console.error('usage: node generate.mjs <app directory> --packages <1 | 2>')
    process.exit(2)
}
// The web app is one page. Its packages (and `@ferrobase/client`) are links to those of the example app, so run
// `pnpm install` in `example/` first.
mkdirSync(join(out, 'app'), { recursive: true })
mkdirSync(join(out, 'node_modules'))
writeFileSync(join(out, 'package.json'), '{ "name": "memory-standin", "private": true, "type": "module" }\n')
writeFileSync(
    join(out, 'app', 'index.tsx'),
    `import { Text } from 'react-native'

export default function Home() {
    return <Text>stand-in</Text>
}
`
)
const modules = join(import.meta.dirname, '..', '..', 'example', 'node_modules')
for (const entry of readdirSync(modules)) symlinkSync(join(modules, entry), join(out, 'node_modules', entry))
for (const pkg of PACKAGES.slice(0, Number(count))) {
    const dir = join(out, 'packages', pkg.name)
    mkdirSync(join(dir, 'server', 'generated'), { recursive: true })
    writeFileSync(join(dir, 'manifest.ts'), manifestSource(pkg.name))
    writeFileSync(join(dir, 'schema.ts'), schemaSource(pkg.collections))
    writeFileSync(join(dir, 'server', 'index.ts'), serverSource(pkg))
    for (let i = 0; i < pkg.modules; i++) {
        writeFileSync(join(dir, 'server', 'generated', `m${i}.ts`), moduleSource(pkg.name, i))
    }
}
