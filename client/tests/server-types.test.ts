// The declarations of `ferrobase:server` (src/server.d.ts) with the generated files of an app
// (tests/fixtures/server/). tsc checks each fixture file in its own run, with the files that an app has
// beside it: the declaration file, the field references, the schema and `users.ts`.
//
// The fixture is an app: `packages/notes/schema.ts`, the extra fields of `users` in `users.ts`, and the server code in
// `packages/notes/server/`. The two generated files in `packages/notes/server/` are the output of `ferrobase types` for
// that schema and `users.ts`: the test `types_of_the_client_fixture_equal_its_files`
// of `crates/ferrobase/tests/types_command.rs` generates them again and compares them, so the two cannot drift.
//
// The fixture runs as an app: a copy of it in a temporary directory, with `node_modules/@ferrobase/client` linked to
// this package. A `/// <reference types="@ferrobase/client/server" />` resolves only through `node_modules`, as in an
// app; tsc does not resolve a type reference through the package's own name.

import { spawnSync } from 'node:child_process'
import { cpSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { basename, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { afterAll, describe, expect, it } from 'vitest'

const client = fileURLToPath(new URL('..', import.meta.url))
const fixture = join(client, 'tests/fixtures/server')
const tsc = join(client, 'node_modules/.bin/tsc')
const shared = ['packages/notes/server/ferrobase-env.d.ts', 'packages/notes/server/ferrobase-fields.ts', 'packages/notes/schema.ts', 'users.ts']
const checked = ['good.ts', 'bad-field.ts', 'bad-user-field.ts', 'bad-order.ts', 'bad-null.ts', 'bad-collection.ts', 'bad-bare-field.ts', 'bad-other-field.ts', 'bad-user-literal.ts', 'bad-kv.ts', 'bad-cron.ts', 'bad-route-user.ts', 'bad-aggregate.ts', 'bad-step.ts', 'bad-registry.ts', 'bad-audit.ts', 'bad-rpc.ts', 'bad-channel.ts', 'bad-convert.ts', 'bad-listener.ts', 'bad-auth-event.ts', 'bad-audit-read.ts', 'bad-build.ts', 'bad-offboard.ts', 'bad-read.ts', 'bad-fields.ts', 'bad-picked.ts', 'bad-loose.ts', 'bad-max-bytes.ts', 'bad-record.ts', 'bad-mail.ts', 'bad-mail-attachment.ts', 'bad-mail-header.ts', 'bad-mail-code.ts']
const MARK = '// error here'

const app = mkdtempSync(join(tmpdir(), 'ferrobase-server-types-'))
afterAll(() => rmSync(app, { recursive: true, force: true }))
cpSync(fixture, app, { recursive: true })
mkdirSync(join(app, 'node_modules/@ferrobase'), { recursive: true })
symlinkSync(client, join(app, 'node_modules/@ferrobase/client'), 'dir')

interface Diagnostic {
    file: string
    line: number
    code: string
    message: string
}

interface Check {
    status: number | null
    diagnostics: Diagnostic[]
    /** The files that tsc read, by base name. */
    files: string[]
    /** The files that tsc read, by full path. */
    paths: string[]
    output: string
}

/** One run of tsc with the fixture's tsconfig, for the shared files and `server/<file>`. */
function check(file: string): Check {
    const config = join(app, `${basename(file, '.ts')}.tsconfig.json`)
    writeFileSync(config, JSON.stringify({ extends: './tsconfig.json', files: [...shared, `packages/notes/server/${file}`] }))
    const result = spawnSync(tsc, ['--noEmit', '--pretty', 'false', '--listFiles', '-p', config], { cwd: client, encoding: 'utf8' })
    const output = `${result.stdout}${result.stderr}`
    const diagnostics: Diagnostic[] = []
    const files: string[] = []
    const paths: string[] = []
    for (const line of output.split('\n')) {
        const match = /^(.+)\((\d+),\d+\): error (TS\d+): (.*)$/.exec(line)
        const last = diagnostics.at(-1)
        if (match !== null) {
            diagnostics.push({ file: basename(match[1] ?? ''), line: Number(match[2]), code: match[3] ?? '', message: match[4] ?? '' })
        } else if (line.startsWith('/')) {
            files.push(basename(line.trim()))
            paths.push(line.trim())
        } else if (line.startsWith(' ') && last !== undefined) {
            // The chain of a diagnostic: the lines under it that say why.
            last.message += `\n${line.trim()}`
        }
    }
    return { status: result.status, diagnostics, files, paths, output }
}

/** The lines (from 1) of the marks in a fixture file of `server/`: one or more, one error on each. */
function markedLines(file: string): number[] {
    const lines = readFileSync(join(fixture, 'packages/notes/server', file), 'utf8').split('\n')
    const marked = lines.flatMap((text, index) => (text.includes(MARK) ? [index + 1] : []))
    expect(marked.length, `${file} has a mark`).toBeGreaterThan(0)
    return marked
}

describe('the declarations of ferrobase:server', () => {
    it('has exactly the fixture files that this test checks', () => {
        const files = readdirSync(fixture, { recursive: true, withFileTypes: true })
            .filter((entry) => entry.isFile())
            .map((entry) => join(entry.parentPath, entry.name).slice(fixture.length + 1))
        // The manifest makes the directory a package of the app; tsc does not read it. The `tsconfig.json` of the package
        // is the third generated file (`ferrobase types` writes it); the checks name their files, so tsc does not use it.
        const extra = ['packages/notes/manifest.ts', 'packages/notes/server/tsconfig.json', 'tsconfig.json']
        expect(files.sort()).toEqual([...shared, ...checked.map((file) => `packages/notes/server/${file}`), ...extra].sort())
    })

    it('S1 finds no error in each call form and context type', () => {
        const result = check('good.ts')
        expect(result.files, result.output).toEqual(expect.arrayContaining(['good.ts', 'server.d.ts', 'filter.ts', ...shared.map((file) => basename(file))]))
        expect(result.diagnostics, result.output).toEqual([])
        expect(result.status, result.output).toBe(0)
        // The server types take the audit log types from the leaf module `auth/events.ts`: the app's own compiler options
        // apply to each `.ts` source that tsc reads, so the connection and the auth client must stay out of the program.
        const client = result.paths.filter((path) => /\/src\/(connection\.ts|auth\/(?!events\.ts$)[^/]+)$/.test(path))
        expect(client, result.output).toEqual([])
    })

    // Each refusal: the file, the code of its one error, and a part of the error's text that gives the reason.
    const refusals: [string, string, string][] = [
        // A field that the collection does not have.
        ['bad-field.ts', 'TS2339', `Property 'colour' does not exist on type 'Fields<"notes/notes">'`],
        // A field that `users` does not have; tsc names the extra field of the app's `users.ts` as the near one.
        ['bad-user-field.ts', 'TS2551', `Property 'nicknam' does not exist on type 'Rec<"users">'. Did you mean 'nickname'?`],
        // `gt` on a bool: the kind of the field is not `ordered`.
        ['bad-order.ts', 'TS2769', `Type '"equality"' is not assignable to type '"ordered"'`],
        // A value whose type has null: only the form of a rule takes it, and its result is no filter of the collection.
        ['bad-null.ts', 'TS2322', `Type 'Filter<string>' is not assignable to type 'Where<"notes/notes"> | undefined'`],
        // A filter of `notes/authors` in a read of `notes/notes`.
        ['bad-collection.ts', 'TS2322', `Type '"notes/authors"' is not assignable to type '"notes/notes"'`],
        // A field reference alone, of the collection or of another one, has no filter mark.
        ['bad-bare-field.ts', 'TS2322', `Property '[filterMark]' is missing in type 'FieldRef<"equality", boolean, "notes/notes">'`],
        ['bad-other-field.ts', 'TS2322', `Property '[filterMark]' is missing in type 'FieldRef<"ordered", string, "notes/authors">'`],
        // A hand-written node of the client's tree has no filter mark, and it is not filter JSON of the collection.
        ['bad-user-literal.ts', 'TS2322', `Property '[filterMark]' is missing in type '{ user: string; }'`],
        // A ttl that is a text: it is milliseconds.
        ['bad-kv.ts', 'TS2322', `Type 'string' is not assignable to type 'number'`],
        // A schedule whose spec is a number.
        ['bad-cron.ts', 'TS2345', `Argument of type 'number' is not assignable to parameter of type 'string'`],
        // `ctx.user` of a public route is `User | null`.
        ['bad-route-user.ts', 'TS18047', `'ctx.user' is possibly 'null'`],
        // A measure function that is not one of the five.
        ['bad-aggregate.ts', 'TS2322', `Type '"median"' is not assignable to type 'AggregateFn'`],
        // A data step has `sql` only: `db` is not on its context.
        ['bad-step.ts', 'TS2339', `Property 'db' does not exist on type 'DataStepContext'`],
        // A registry that the core and no package of the server declares: the core declares only `ferrobase.audit`.
        ['bad-registry.ts', 'TS2345', `Argument of type '"search.sources"' is not assignable to parameter of type '"ferrobase.audit"'`],
        // An entry of the audit log with a member that `AuditDecl` does not have.
        ['bad-audit.ts', 'TS2353', `Object literal may only specify known properties, and 'owner' does not exist in type 'AuditDecl'`],
        // The context of a function of `rpc.define` has no `params`.
        ['bad-rpc.ts', 'TS2339', `Property 'params' does not exist on type 'RpcContext'`],
        // A row rule of a channel has only `read` and `update`.
        ['bad-channel.ts', 'TS2322', `Type '"delete"' is not assignable to type '"read" | "update"'`],
        // `read` gives the model of `docx` and `xlsx` only.
        ['bad-convert.ts', 'TS2322', `Type '"pdf"' is not assignable to type '"docx" | "xlsx"'`],
        // R6 (plan 3c-2): a `next` of a listener result that is not one of the three forms of a frame.
        ['bad-listener.ts', 'TS2322', `Type '"word"' is not assignable to type 'NextFrame | undefined'`],
        // A filter of `ctx.auth.events` whose event is no name of the audit log.
        ['bad-auth-event.ts', 'TS2322', `Type '"note.opened"' is not assignable to type 'AuthEventName | undefined'`],
        // A query of `db.auditLog` whose operation is no operation of the audit log.
        ['bad-audit-read.ts', 'TS2322', `Type '"read"' is not assignable to type 'AuditOp'`],
        // The build identity is read-only.
        ['bad-build.ts', 'TS2540', "Cannot assign to 'commit' because it is a read-only property"],
        // The new owner of an offboard hook is null in Keep mode.
        ['bad-offboard.ts', 'TS18047', `'ctx.to' is possibly 'null'`],
        // `db.read` acts for a user outside a transaction: full authority (`db`), a transaction (`tx`, `tx.as(user)`) and
        // a guard have no `read`. Each of the four marked lines has this error.
        ['bad-read.ts', 'TS2339', `Property 'read' does not exist on type`],
        // A `fields` list of `db.find` and `db.get` that names no field of the collection.
        ['bad-fields.ts', 'TS2322', `Type '"nope"' is not assignable to type 'ReadField<"notes/notes">'`],
        // A record of a read with `fields` has only `id`, `_version` and the named fields: `count` is a field of `notes/notes`.
        ['bad-picked.ts', 'TS2339', "Property 'count' does not exist on type"],
        // A list typed as an array of names, not a tuple, can hold fewer names: each named field is optional.
        ['bad-loose.ts', 'TS2322', `| undefined' is not assignable to type '`],
        // `maxBytes` with `expand`: with `maxBytes`, the type of `expand` is `undefined`.
        ['bad-max-bytes.ts', 'TS2322', `Type 'string[]' is not assignable to type 'undefined'`],
        // `record` on `batch` and `delete`, which give no record (ruling R18 of G118).
        ['bad-record.ts', 'TS2353', `Object literal may only specify known properties, and 'record' does not exist in type 'WriteOptions'`],
        // A recipient that is a number, and a limit read as a text. Each of the two marked lines has this error.
        ['bad-mail.ts', 'TS2322', "Type 'number' is not assignable to type"],
        // An attachment with no `type`.
        ['bad-mail-attachment.ts', 'TS2741', "Property 'type' is missing"],
        // An `autoSubmitted` that is not one of the four values.
        ['bad-mail-header.ts', 'TS2322', `Type '"yes"' is not assignable to type`],
        // A code that `mail.send` never gives.
        ['bad-mail-code.ts', 'TS2322', `Type '"mail_lost"' is not assignable to type`],
    ]
    for (const [file, code, reason] of refusals) {
        it(`S2 refuses ${file} on its marked lines with ${code}`, () => {
            const result = check(file)
            const lines = markedLines(file)
            expect(result.files, result.output).toContain(file)
            expect(
                result.diagnostics.map((item) => ({ at: `${item.file}:${item.line}`, code: item.code })),
                result.output
            ).toEqual(lines.map((line) => ({ at: `${file}:${line}`, code })))
            for (const item of result.diagnostics) expect(item.message, result.output).toContain(reason)
            expect(result.status).not.toBe(0)
        })
    }
})

// T2 (plan 4a-2, ruling 15): `tsc -p packages/<p>/server` checks a package with the schemas that it can address. The app
// has two packages with no peer link. The generated files of `solo` (the text that `ferrobase types` writes, as
// `crates/ferrobase/tests/types_packages.rs` checks) name only the schema of `solo`, so a call on a collection of `notes`
// is a type error and a call on a collection of `solo` is not.
describe('the generated tsconfig of a package', () => {
    const SOLO_SCHEMA = `import { collection, defineSchema, text } from '@ferrobase/client/schema'

export default defineSchema({
    items: collection({ fields: { title: text() }, rules: {} }),
})
`
    const SOLO_ENV = `// Generated by ferrobase. Do not edit or format.
/// <reference types="@ferrobase/client/server" />
import type solo from '../../solo/schema'
declare module 'ferrobase:server' {
    interface Schemas {
        solo: typeof solo
    }
}
`
    const TSCONFIG = `{
    "//": "Generated by ferrobase. Do not edit. tsc -p packages/<name>/server checks this package with the schemas that it can address.",
    "extends": "../../../tsconfig.json",
    "include": ["."],
    "exclude": ["**/*.test.*", "**/*.spec.*"]
}
`
    const soloApp = mkdtempSync(join(tmpdir(), 'ferrobase-server-types-solo-'))
    afterAll(() => rmSync(soloApp, { recursive: true, force: true }))
    const write = (file: string, text: string) => {
        mkdirSync(join(soloApp, file, '..'), { recursive: true })
        writeFileSync(join(soloApp, file), text)
    }
    // The root `tsconfig.json` of the app has no `files`, as the example's has none: the `include` of the package config
    // then decides what tsc reads.
    const { compilerOptions } = JSON.parse(readFileSync(join(fixture, 'tsconfig.json'), 'utf8')) as { compilerOptions: object }
    write('tsconfig.json', JSON.stringify({ compilerOptions }))
    mkdirSync(join(soloApp, 'node_modules/@ferrobase'), { recursive: true })
    symlinkSync(client, join(soloApp, 'node_modules/@ferrobase/client'), 'dir')
    // `notes` is in the app, with its schema and its own declarations: `solo` does not read them.
    cpSync(join(fixture, 'packages/notes/schema.ts'), join(soloApp, 'packages/notes/schema.ts'))
    mkdirSync(join(soloApp, 'packages/notes/server'), { recursive: true })
    cpSync(join(fixture, 'packages/notes/server/ferrobase-env.d.ts'), join(soloApp, 'packages/notes/server/ferrobase-env.d.ts'))
    write('packages/solo/schema.ts', SOLO_SCHEMA)
    write('packages/solo/server/ferrobase-env.d.ts', SOLO_ENV)
    write('packages/solo/server/tsconfig.json', TSCONFIG)

    function packageCheck(call: string): { status: number | null; output: string } {
        write(
            'packages/solo/server/index.ts',
            `import { db } from 'ferrobase:server'\n\nexport async function run(): Promise<void> {\n    await db.find(${call})\n}\n`
        )
        const result = spawnSync(tsc, ['--noEmit', '--pretty', 'false', '-p', join(soloApp, 'packages/solo/server')], {
            cwd: client,
            encoding: 'utf8',
        })
        return { status: result.status, output: `${result.stdout}${result.stderr}` }
    }

    it('T2 refuses a collection of a package that is not a peer, and the same call on its own collection passes', () => {
        const refused = packageCheck(`'notes/notes'`)
        expect(refused.status, refused.output).not.toBe(0)
        expect(refused.output).toContain('index.ts')
        expect(refused.output).toContain('notes/notes')

        const passes = packageCheck(`'solo/items'`)
        expect(passes.output).toBe('')
        expect(passes.status).toBe(0)
    })
})
