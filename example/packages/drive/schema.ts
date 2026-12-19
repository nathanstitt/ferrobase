import { and, bool, collection, date, defineSchema, enumOf, eq, exists, file, isNull, or, relation, type RuleExpr, text, user } from '@ferrobase/client/schema'

// The files of the example app (DAV spec section 22), which the DAV package serves through its `dav.files` entry. A
// share gives one user the rights of `reader` or `writer` on one item. The rule language has one join level and no
// recursion: a share of a folder reaches the rows directly below it, not the rows two levels below (plan dav-2, ruling 20).
//
// The two collections name each other in their rules. Each rule has the return type `RuleExpr`, so that TypeScript does
// not need the type of one constant to infer the type of the other.

const shares = collection({
    fields: {
        item: relation('items', { required: true, onDelete: 'cascade' }),
        user: relation('users', { required: true, onDelete: 'cascade' }),
        role: enumOf(['reader', 'writer']),
    },
    indexes: [{ fields: ['item', 'user'], unique: true }, { fields: ['user'] }],
    rules: {
        // The user of the share, and the owner of the item, read it. Only the owner of the item changes its shares.
        read: (share): RuleExpr => or(eq(share.user, user.id), exists(items, (item) => and(eq(item.id, share.item), eq(item.owner, user.id)))),
        create: (share): RuleExpr => exists(items, (item) => and(eq(item.id, share.item), eq(item.owner, user.id))),
        update: (share): RuleExpr => exists(items, (item) => and(eq(item.id, share.item), eq(item.owner, user.id))),
        delete: (share): RuleExpr => exists(items, (item) => and(eq(item.id, share.item), eq(item.owner, user.id))),
    },
})

const items = collection({
    fields: {
        // Empty for a root item. Deleting a folder deletes the rows below it.
        parent: relation('items', { onDelete: 'cascade' }),
        name: text({ required: true }),
        is_folder: bool({ required: true }),
        // The bytes of a file; empty for a folder.
        file: file({ maxBytes: 1073741824 }),
        owner: relation('users', { required: true, onDelete: 'cascade' }),
        // The time of a soft delete; empty for a row that is not in the trash. The server code marks each row below a
        // trashed folder too.
        trashed_at: date(),
        // The time of the last write; the server code sets it.
        updated: date(),
    },
    indexes: [{ fields: ['parent'] }, { fields: ['owner'] }],
    rules: {
        read: (item): RuleExpr =>
            or(
                eq(item.owner, user.id),
                exists(shares, (share) => and(eq(share.item, item.id), eq(share.user, user.id))),
                exists(shares, (share) => and(eq(share.item, item.parent), eq(share.user, user.id)))
            ),
        // A write as the owner needs the user's own tree: a root row, or a row in a folder that the user owns. Else a
        // user could put a row of their own into a folder of another user. A `writer` share of the parent also lets a
        // user write there. On an update both the stored row and the new row must pass (README, "Rules"), so a row
        // cannot move into a folder of another user.
        create: (item): RuleExpr =>
            or(
                and(
                    eq(item.owner, user.id),
                    or(isNull(item.parent), exists(items, (folder) => and(eq(folder.id, item.parent), eq(folder.owner, user.id))))
                ),
                exists(shares, (share) => and(eq(share.item, item.parent), eq(share.user, user.id), eq(share.role, 'writer')))
            ),
        update: (item): RuleExpr =>
            or(
                and(
                    eq(item.owner, user.id),
                    or(isNull(item.parent), exists(items, (folder) => and(eq(folder.id, item.parent), eq(folder.owner, user.id))))
                ),
                exists(shares, (share) => and(eq(share.item, item.id), eq(share.user, user.id), eq(share.role, 'writer'))),
                exists(shares, (share) => and(eq(share.item, item.parent), eq(share.user, user.id), eq(share.role, 'writer')))
            ),
        delete: (item): RuleExpr =>
            or(
                eq(item.owner, user.id),
                exists(shares, (share) => and(eq(share.item, item.id), eq(share.user, user.id), eq(share.role, 'writer'))),
                exists(shares, (share) => and(eq(share.item, item.parent), eq(share.user, user.id), eq(share.role, 'writer')))
            ),
    },
    fieldRules: {
        // A new row is the writer's own. On an update the rule is judged on the stored row (README, "fieldRules"), so a
        // `writer` share cannot set `owner` to take a row; the owner cannot give it away either, because the new row
        // must pass the update rule.
        owner: { write: (item) => eq(item.owner, user.id) },
    },
})

export default defineSchema({ items, shares })
