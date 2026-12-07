// A package of the client tests' own app (tests/global-setup.ts copies it into the copy of the
// example as `packages/rules`): one collection for each rule form of part 1b, used by tests/rules.test.ts.
import { and, bool, collection, defineSchema, enumOf, eq, exists, inList, int, isNull, not, or, relation, text, user } from '@ferrobase/client/schema'

const isAdmin = () => eq(user.role, 'admin')

// `exists` needs the collection definition of `members`, so the collections are constants first.
const projects = collection({
    fields: { name: text({ required: true }) },
    rules: { read: () => and(), create: isAdmin, update: isAdmin, delete: isAdmin },
})

// A member row links a user to a project. A user reads the own member rows; an admin reads and writes all of them.
const members = collection({
    fields: {
        project: relation('projects', { required: true, onDelete: 'cascade' }),
        user: relation('users', { required: true, onDelete: 'cascade' }),
    },
    rules: { read: (m) => or(eq(m.user, user.id), isAdmin()), create: isAdmin, update: isAdmin, delete: isAdmin },
})

// A task is readable by a member of its project (and by an admin).
const tasks = collection({
    fields: {
        project: relation('projects', { required: true, onDelete: 'cascade' }),
        title: text({ required: true }),
    },
    rules: {
        read: (task) => or(isAdmin(), exists(members, (m) => and(eq(m.project, task.project), eq(m.user, user.id)))),
        create: isAdmin,
        update: isAdmin,
        delete: isAdmin,
    },
})

// Everyone reads every report; only its owner changes it; the owner or an admin deletes it.
const reports = collection({
    fields: {
        title: text({ required: true }),
        owner: relation('users', { required: true, onDelete: 'cascade' }),
    },
    rules: {
        read: () => and(),
        create: (report) => eq(report.owner, user.id),
        update: (report) => eq(report.owner, user.id),
        delete: (report) => or(eq(report.owner, user.id), isAdmin()),
    },
})

// Everyone reads and updates every staff row. Only the owner and an admin read `salary`; only an admin
// changes it. `owner` decides who reads `salary`, so only an admin changes `owner` too: else any user
// could set the owner to herself and read the salary.
const staff = collection({
    fields: {
        title: text({ required: true }),
        owner: relation('users', { required: true, onDelete: 'cascade' }),
        salary: int(),
    },
    fieldRules: {
        owner: { write: isAdmin },
        salary: { read: (row) => or(eq(row.owner, user.id), isAdmin()), write: isAdmin },
    },
    rules: { read: () => and(), create: () => and(), update: () => and(), delete: () => and() },
})

// A ticket's owner reads it in every state; other users read it only when it is open or closed.
const tickets = collection({
    fields: {
        title: text({ required: true }),
        owner: relation('users', { required: true, onDelete: 'cascade' }),
        state: enumOf(['draft', 'open', 'closed'], { default: 'draft' }),
    },
    rules: {
        read: (ticket) => or(eq(ticket.owner, user.id), inList(ticket.state, ['open', 'closed'])),
        create: (ticket) => eq(ticket.owner, user.id),
        update: (ticket) => eq(ticket.owner, user.id),
        delete: (ticket) => eq(ticket.owner, user.id),
    },
})

// A row of `locks` is updated only when it is not locked: `not(eq(locked, true))` is unknown when `locked` is
// null, so the update is denied (section 4 of the null design). `locks2` has the rewritten rule, which allows it.
const locks = collection({
    fields: { locked: bool(), title: text() },
    rules: { read: () => and(), create: () => and(), update: (row) => not(eq(row.locked, true)), delete: () => and() },
})

const locks2 = collection({
    fields: { locked: bool(), title: text() },
    rules: { read: () => and(), create: () => and(), update: (row) => or(isNull(row.locked), eq(row.locked, false)), delete: () => and() },
})

export default defineSchema({ projects, members, tasks, reports, staff, tickets, locks, locks2 })
