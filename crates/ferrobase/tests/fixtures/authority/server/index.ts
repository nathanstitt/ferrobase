// The server code of the proofs of Task 15. One fixed module for every case: the tests change the rules of the schema,
// never the code. Each entry is a job that a test runs with `Pool::run_for_tests`.
import { and, eq, fieldRefs, gt, gte, inList, isNull, lt, lte, ne, not, or } from '@ferrobase/client/filter'
import { can, db, hooks, jobs, reject } from 'ferrobase:server'

const ITEMS = 'notes/items'

/** The user of a payload, as `db.as` and `can` take it. */
type Caller = { id: string; role: string }

/** One write of a case: `record` for a create, `set` for an update. */
type Op = { operation: 'create' | 'update' | 'delete'; id: string; record: Record<string, unknown>; set: Record<string, unknown> }

/**
 * The calls of a view of the database (`db`, `db.as(user)`, `tx.as(user)`) that the jobs use. The rules of each case
 * differ, so the jobs name the collections by text, which the generated types do not know.
 */
type View = {
    find(address: string, options: object): Promise<Array<Record<string, unknown>>>
    get(address: string, id: string): Promise<unknown>
    create(address: string, record: object): Promise<unknown>
    update(address: string, id: string, set: object): Promise<unknown>
    delete(address: string, id: string): Promise<unknown>
}

/**
 * `jobs.define` for a job whose result a test reads (`Pool::run_for_tests` gives the result of the function as JSON
 * text). A job of an app returns nothing; these jobs are test entries.
 */
type TestJob = (context: { payload: unknown }) => Promise<unknown>
const define = (name: string, run: TestJob): void =>
    (jobs as unknown as { define(name: string, run: TestJob): void }).define(name, run)

/** `can` with the collection named by text. */
const canDo = can as unknown as (user: Caller, operation: string, address: string, record: object, set?: object) => Promise<boolean>

// A create whose note is `guarded` is refused by a guard: the guards of a write of `db.as(user)` are in the comparison
// of `authority_property.rs` (mutation (e)).
hooks.guard(ITEMS, 'create', ({ values }) => {
    if (values && values.note === 'guarded') throw reject('guarded', 'The note is guarded', { field: 'note' })
})

// A hook of `server_sql.rs`: a raw write must not run it.
hooks.before('notes/members', 'update', ({ record }) => {
    record.item = 'hooked'
})

/** The write of `op` on `view`. */
function writeOf(view: View, op: Op): Promise<unknown> {
    if (op.operation === 'create') return view.create(ITEMS, op.record)
    if (op.operation === 'update') return view.update(ITEMS, op.id, op.set)
    return view.delete(ITEMS, op.id)
}

/** `ok`, or the code of the error of `run`. */
async function codeOf(run: () => Promise<unknown>): Promise<string> {
    try {
        await run()
        return 'ok'
    } catch (error) {
        return typeof error === 'object' && error !== null && 'code' in error ? String(error.code) : `thrown: ${String(error)}`
    }
}

/** Thrown to roll back the transaction of `check`. */
class Rollback extends Error {}

// What `db.as(user)` gives for one case and one user: the records of a find with the case's filter, a get of the op's
// id, the result of the write (inside a transaction that is rolled back, or with `outside` as a plain write), and `can`.
define('check', async ({ payload }) => {
    const { user, op, filter, outside } = payload as { user: Caller; op: Op; filter: unknown; outside: boolean }
    const as = db.as(user) as unknown as View
    const find = await as.find(ITEMS, filter === null ? {} : { where: filter })
    const get = await as.get(ITEMS, op.id)
    const record = op.operation === 'create' ? op.record : { id: op.id }
    const allowed = await canDo(user, op.operation, ITEMS, record, op.operation === 'update' ? op.set : undefined)
    const readable = await canDo(user, 'read', ITEMS, { id: op.id })
    let write = 'not run'
    if (outside) {
        write = await codeOf(() => writeOf(as, op))
    } else {
        try {
            await db.transaction(async (tx) => {
                write = await codeOf(() => writeOf((tx as unknown as { as(user: Caller): View }).as(user), op))
                throw new Rollback('roll back')
            })
        } catch (error) {
            if (!(error instanceof Rollback)) write = `transaction: ${String(error)}`
        }
    }
    return { find, get, write, can: allowed, canRead: readable }
})

/** The `sql` of `db`, of a transaction or of a hook. */
type Sql = (text: TemplateStringsArray, ...values: unknown[]) => Promise<unknown>

// The 22 statements of spec 6.5 that server code may not run, each a constant template: a template cannot come from a
// variable, which is the point of the API.
const FORBIDDEN: ReadonlyArray<(sql: Sql) => Promise<unknown>> = [
    (sql) => sql`CREATE TABLE x (a)`,
    (sql) => sql`CREATE INDEX i ON notes_items (title)`,
    (sql) => sql`CREATE TRIGGER t AFTER INSERT ON notes_items BEGIN SELECT 1; END`,
    (sql) => sql`CREATE VIEW v AS SELECT 1`,
    (sql) => sql`DROP TABLE notes_items`,
    (sql) => sql`ALTER TABLE notes_items ADD COLUMN x`,
    (sql) => sql`ALTER TABLE notes_items RENAME TO y`,
    (sql) => sql`PRAGMA foreign_keys = OFF`,
    (sql) => sql`PRAGMA journal_mode = DELETE`,
    (sql) => sql`ATTACH DATABASE ':memory:' AS other`,
    (sql) => sql`DETACH DATABASE main`,
    (sql) => sql`INSERT INTO _meta (key, value) VALUES ('seq', 0)`,
    (sql) => sql`UPDATE _meta SET value = 0`,
    (sql) => sql`DELETE FROM _writes`,
    (sql) => sql`DELETE FROM _tombstones`,
    (sql) => sql`INSERT INTO _jobs (id) VALUES ('x')`,
    (sql) => sql`DELETE FROM _migrations`,
    (sql) => sql`UPDATE notes_items SET _seq = 0`,
    (sql) => sql`UPDATE notes_items SET _version = 1`,
    (sql) => sql`UPDATE notes_items SET title = 'x', _seq = 0`,
    (sql) => sql`VACUUM`,
    (sql) => sql`REINDEX`,
]

// The code of each forbidden statement with full authority, outside a transaction (`where: 'db'`) or inside
// `db.transaction` (`'tx'`).
define('forbidden', async ({ payload }) => {
    const { where } = payload as { where: 'db' | 'tx' }
    const codes: string[] = []
    if (where === 'db') {
        for (const statement of FORBIDDEN) codes.push(await codeOf(() => statement(db.sql as unknown as Sql)))
        return codes
    }
    await db.transaction(async (tx) => {
        for (const statement of FORBIDDEN) codes.push(await codeOf(() => statement(tx.sql as unknown as Sql)))
    })
    return codes
})

// The same statements in a `before` hook: the create of a member runs the statement whose index is in `item`, and puts
// its code in `user`.
hooks.before('notes/members', 'create', async ({ record, db: hookDb }) => {
    const statement = FORBIDDEN[Number(record.item)]
    if (statement !== undefined) record.user = await codeOf(() => statement(hookDb.sql as unknown as Sql))
})

// A raw update of a title: it feeds the subscriptions.
define('raw_title', async ({ payload }) => {
    const { id, title } = payload as { id: string; title: string }
    await db.sql`UPDATE notes_items SET title = ${title} WHERE id = ${id}`
    return 'ok'
})

// A raw update of a member: the `before` hook of members (which sets `item` to `hooked`) must not run.
define('raw_member', async ({ payload }) => {
    const { id } = payload as { id: string }
    await db.sql`UPDATE notes_members SET user = 'raw' WHERE id = ${id}`
    return 'ok'
})

// `db.sql` called with a string, and `db.as(user).sql`.
define('sql_misuse', async ({ payload }) => {
    const { user } = payload as { user: Caller }
    const string = await codeOf(() => (db.sql as unknown as (text: string) => Promise<unknown>)('SELECT 1'))
    const asUser = await codeOf(() => (db.as(user) as unknown as { sql: Sql }).sql`SELECT 1`)
    return { string, asUser }
})

// The private table of the installed packages (plan 4a-1, Task 9): each statement on it is refused, and the twin read of a
// constant runs.
define('packages_probe', async () => ({
    read: await codeOf(() => db.sql`SELECT * FROM _packages`),
    count: await codeOf(() => db.sql`SELECT count(*) FROM _packages`),
    insert: await codeOf(() => db.sql`INSERT INTO _packages (name) VALUES ('x')`),
    update: await codeOf(() => db.sql`UPDATE _packages SET version = '9.9.9'`),
    delete: await codeOf(() => db.sql`DELETE FROM _packages`),
    twin: await codeOf(() => db.sql`SELECT 1`),
}))

/** A filter described as data, which `built` turns into a filter of the real builder functions. */
type Description =
    | { op: 'eq' | 'ne' | 'lt' | 'lte' | 'gt' | 'gte'; field: string; value: unknown }
    | { op: 'in'; field: string; values: unknown[] }
    | { op: 'isNull'; field: string }
    | { op: 'and' | 'or'; items: Description[] }
    | { op: 'not'; item: Description }

const fields = fieldRefs(ITEMS, ['id', 'title', 'n', 'done', 'owner', 'secret', 'note']) as unknown as Record<string, unknown>

/** The builder functions, named by text: the description chooses them, as a test chooses an operator. */
type Two = (left: unknown, right: unknown) => unknown
const COMPARE = { eq, ne, lt, lte, gt, gte } as unknown as Record<string, Two>
const all = and as unknown as (...filters: unknown[]) => unknown
const any = or as unknown as (...filters: unknown[]) => unknown
const negated = not as unknown as (filter: unknown) => unknown
const nullTest = isNull as unknown as (field: unknown) => unknown
const listTest = inList as unknown as (field: unknown, values: unknown[]) => unknown

function built(description: Description): unknown {
    switch (description.op) {
        case 'and':
            return all(...description.items.map(built))
        case 'or':
            return any(...description.items.map(built))
        case 'not':
            return negated(built(description.item))
        case 'isNull':
            return nullTest(fields[description.field])
        case 'in':
            return listTest(fields[description.field], description.values)
        default: {
            const compare = COMPARE[description.op]
            if (compare === undefined) throw new Error(`unknown operator ${description.op}`)
            return compare(fields[description.field], description.value)
        }
    }
}

// The ids of the records of `db.find` (with full authority, or as `user`) of the collection `address` (`notes/items` when
// none is given) with a filter of the builder (`description`) or of the JSON form (`json`); or the code and the
// message of the error.
define('find', async ({ payload }) => {
    const { user, description, json, address } = payload as {
        user: Caller | null
        description?: Description
        json?: unknown
        address?: string
    }
    const view = (user === null ? db : db.as(user)) as unknown as View
    try {
        const where = description === undefined ? json : built(description)
        const records = await view.find(address ?? ITEMS, { where })
        return { ids: records.map((record) => String(record.id)) }
    } catch (error) {
        if (typeof error === 'object' && error !== null && 'message' in error) {
            const code = 'code' in error ? String(error.code) : 'thrown'
            return { code, message: String(error.message) }
        }
        return { code: 'thrown', message: String(error) }
    }
})
