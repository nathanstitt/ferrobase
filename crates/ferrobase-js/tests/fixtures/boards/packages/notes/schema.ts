// The schema of the boards fixture (docs/specs/2026-12-06-js-runtime-3-design.md, section 16.3): the cases of the
// survey, each a hook of server/index.ts. The package is `notes`: the test server of the Rust tests serves one package
// of that name. A member of a project reads and writes its rows; the secret of a card is read by owners only.
import { and, bool, collection, defineSchema, eq, exists, int, or, relation, text, user } from '@ferrobase/client/schema'

// The members of the projects. Every signed-in user reads and writes them: the rule of the last owner is a hook.
const members = collection({
    fields: {
        project: relation('projects', { required: true, onDelete: 'cascade' }),
        user: relation('users', { required: true, onDelete: 'cascade' }),
        role: text({ required: true, default: 'member' }),
    },
    rules: {
        read: () => and(),
        create: () => and(),
        update: () => and(),
        delete: () => and(),
    },
})

export default defineSchema({
    projects: collection({
        fields: {
            name: text({ required: true }),
            // The number of the next card. Only server code (the `before` hook of cards) writes it.
            next_card_number: int({ required: true, default: 1 }),
        },
        rules: {
            read: (project) => exists(members, (m) => and(eq(m.project, project.id), eq(m.user, user.id))),
            create: () => and(),
            update: (project) => exists(members, (m) => and(eq(m.project, project.id), eq(m.user, user.id))),
            delete: (project) => exists(members, (m) => and(eq(m.project, project.id), eq(m.user, user.id))),
        },
        fieldRules: {
            next_card_number: { write: () => or() },
        },
    }),
    members,
    folders: collection({
        fields: {
            project: relation('projects', { required: true, onDelete: 'cascade' }),
            parent: relation('folders', { onDelete: 'setNull' }),
            name: text(),
        },
        rules: {
            read: (folder) => exists(members, (m) => and(eq(m.project, folder.project), eq(m.user, user.id))),
            create: (folder) => exists(members, (m) => and(eq(m.project, folder.project), eq(m.user, user.id))),
            update: (folder) => exists(members, (m) => and(eq(m.project, folder.project), eq(m.user, user.id))),
            delete: (folder) => exists(members, (m) => and(eq(m.project, folder.project), eq(m.user, user.id))),
        },
    }),
    cards: collection({
        fields: {
            project: relation('projects', { required: true, onDelete: 'cascade' }),
            title: text({ required: true }),
            // The hooks fill the next three: the number of the card in its project, the slug of its title, and a secret.
            number: int(),
            slug: text(),
            secret: text(),
        },
        rules: {
            read: (card) => exists(members, (m) => and(eq(m.project, card.project), eq(m.user, user.id))),
            create: (card) => exists(members, (m) => and(eq(m.project, card.project), eq(m.user, user.id))),
            update: (card) => exists(members, (m) => and(eq(m.project, card.project), eq(m.user, user.id))),
            delete: (card) => exists(members, (m) => and(eq(m.project, card.project), eq(m.user, user.id))),
        },
        fieldRules: {
            // A field rule cannot read another collection (no `exists`): the owners are the users with the role `owner`.
            secret: { read: () => eq(user.role, 'owner') },
        },
    }),
    entries: collection({
        fields: {
            project: relation('projects', { required: true, onDelete: 'cascade' }),
            posted: bool({ required: true, default: false }),
            // The sum of the amounts of the lines; the `beforeCommit` hook of lines keeps it.
            total: int({ required: true, default: 0 }),
        },
        rules: {
            read: (entry) => exists(members, (m) => and(eq(m.project, entry.project), eq(m.user, user.id))),
            create: (entry) => exists(members, (m) => and(eq(m.project, entry.project), eq(m.user, user.id))),
            update: (entry) => exists(members, (m) => and(eq(m.project, entry.project), eq(m.user, user.id))),
            delete: (entry) => exists(members, (m) => and(eq(m.project, entry.project), eq(m.user, user.id))),
        },
    }),
    lines: collection({
        fields: {
            entry: relation('entries', { required: true, onDelete: 'cascade' }),
            amount: int({ required: true }),
        },
        // A line has no project of its own: a rule reads one collection away at most, so lines are open.
        rules: {
            read: () => and(),
            create: () => and(),
            update: () => and(),
            delete: () => and(),
        },
    }),
    // The notices that the job `card-notice` writes.
    notices: collection({
        fields: {
            card: text({ required: true }),
        },
        rules: {
            read: () => and(),
        },
    }),
})
