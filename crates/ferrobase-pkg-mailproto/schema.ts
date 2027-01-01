import {
    and,
    bool,
    collection,
    date,
    defineSchema,
    enumOf,
    eq,
    exists,
    ferrobaseTables,
    file,
    inList,
    int,
    isNull,
    json,
    MANAGER_ROLES_MARKER,
    ne,
    not,
    type Operand,
    or,
    real,
    relation,
    session,
    text,
    user,
} from '@ferrobase/client/schema'

// The collections of the mail package `mailproto` (spec 9.1, 9.2 and 9.4; plan mail-2, rulings 7-11, 43, 44, 49, 53 and
// 54). The rules decide who reads each message, so each rule is strict:
//
// - A member of a mailbox is a user with a `members` row of the mailbox, direct or through a group (ruling 8): two
//   `exists`, the second with a join step on the built-in `group_members` (`ferrobaseTables`). The join step counts 2, so one member test
//   counts 3 of the limit of 8.
// - In each pair of an `exists`, one side cannot be null (a required field, `id` or `user.id`), so that null never
//   matches null.
// - A manager is a user whose role is in `auth.managerRoles` (ruling 9). The server fills the marker at start. With an
//   empty setting, no user is a manager.
// - A field that only the server writes has the write rule `or()`, which no user passes. A collection with no write
//   rule refuses each client write (only `system()` writes it).
// - A user who is not signed in reads nothing. A guest or a deleted user reads no row of the shared lists (domains,
//   domain groups, addresses), and no row of a mailbox, also with a `members` row (spec 11.3). A deleted user also
//   reads and deletes no identity of its own.
// - Each mailbox has shared state: one `states` row for each message, one `thread_states` row for each thread, and one
//   set of folders. A `reader` member reads them and writes none of them (spec 9.1). A draft is shared in the same way:
//   each member reads it and each writer changes its state row (`messages.sent_by` keeps who wrote it). The draft marker
//   of a state row is a null `thread`, which only the server writes.
// - A manager reads each shared mailbox and its `members` rows, not its mail.
// - A thread row has what a list row needs: the subject of the newest message and the names of the senders; a draft is
//   in no thread.
// - A closed address takes no mail and sends none; it stays, so each message keeps its `delivered_to`.
// - The cost of each rule in `exists` (at most 8; a join step counts 2) is in the comment of the rule. `member` costs 3
//   and `writer` costs 6. `states.update` and `folders.update` are at 8 of 8.

/** A user whose role is a manager role. */
const manager = () => inList(user.role, [MANAGER_ROLES_MARKER])

/** A signed-in user who is not a guest. */
const notAGuest = () => ne(user.role, 'guest')

/** A user of mail: not a guest and not deleted. The delete of a user (core spec 6a) keeps its `members` rows and sets its
 * role to the empty text, which core never gives a live user; core also ends its sessions. The test costs no `exists`.
 * It relies on that empty role: the test `a_deleted_user_has_the_empty_role` fails if core stops writing it. */
const aMailUser = () => and(notAGuest(), ne(user.role, ''))

/** A user of mail who is a member of `mailbox` with any role: the read test of the mailbox's rows [3]. */
function member(mailbox: Operand) {
    return and(aMailUser(), memberOf(mailbox))
}

/** A user of mail who is an `owner` or a `member` of `mailbox` (not a `reader`): the write test [6]. */
function writer(mailbox: Operand) {
    return and(aMailUser(), or(memberOf(mailbox, 'owner'), memberOf(mailbox, 'member')))
}

/** The write rule of a field that only the server writes: no user passes it. */
const serverOnly = { write: () => or() }

/** A user with a direct `members` row of `mailbox`, or a row of a group of the user; with `role`, only rows of that role. */
function memberOf(mailbox: Operand, role?: 'owner' | 'member') {
    return or(
        exists(members, (m) => and(eq(m.mailbox, mailbox), eq(m.user, user.id), ...roleIs(m.role, role))),
        exists(members, (m) => and(eq(m.mailbox, mailbox), ...roleIs(m.role, role)), {
            through: [ferrobaseTables.group_members, (g, m) => and(eq(g.group_id, m.group_id), eq(g.user, user.id))],
        })
    )
}

/** The pair of a role test: none with no role. */
function roleIs(field: Operand, role?: 'owner' | 'member') {
    return role === undefined ? [] : [eq(field, role)]
}

/** Exactly one of two fields holds a value. */
function exactlyOne(a: Operand, b: Operand) {
    return or(and(not(isNull(a)), isNull(b)), and(isNull(a), not(isNull(b))))
}

/** The local parts that only a manager gives to an address: the catch-all and the role names of RFC 2142. */
const RESERVED_LOCAL_PARTS = ['*', 'postmaster', 'abuse']

/** A user of mail who is an `owner` of `mailbox`: the write test of its `members` rows [3]. A guest or a deleted user
 * keeps an `owner` row (the reconciler does not remove it) but writes nothing of the mailbox (spec 11.3). */
function owner(mailbox: Operand) {
    return and(aMailUser(), memberOf(mailbox, 'owner'))
}

/** An owner of `mailbox` (not a guest) when `mailbox` is a shared mailbox (an address of a shared mailbox) [4]. */
function sharedOwner(mailbox: Operand) {
    return and(owner(mailbox), exists(mailboxes, (b) => and(eq(b.id, mailbox), eq(b.kind, 'shared'))))
}

/** A manager, or an owner of a shared mailbox who writes an address that is not reserved and is no user's email name. */
function managerOrSharedOwnerWrites(row: { mailbox: Operand; local_part: Operand }) {
    return or(
        manager(),
        and(
            sharedOwner(row.mailbox),
            not(inList(row.local_part, RESERVED_LOCAL_PARTS)),
            not(exists(profiles, (p) => eq(p.email_name, row.local_part)))
        )
    )
}

const domains = collection({
    fields: {
        name: text({ required: true, unique: true }),
        status: enumOf(['pending', 'active', 'failing'], { required: true, default: 'pending' }),
        checks: json(),
        checked_at: date(),
        coverage: enumOf(['everyone', 'groups', 'manual'], { required: true, default: 'everyone' }),
        inbound: bool({ required: true, default: true }),
        outbound: bool({ required: true, default: true }),
    },
    rules: {
        read: aMailUser,
        create: manager,
        update: manager,
        // A domain delete is refused while a message names an address of the domain: its cascade would delete that
        // address and so rewrite `delivered_to` of each such message (G226). To stop such a domain, a manager sets
        // `inbound` and `outbound` to false and closes its addresses. [2]
        delete: (row) =>
            and(
                manager(),
                not(
                    exists(addresses, (a) => eq(a.domain, row.id), {
                        through: [messages, (m, a) => eq(m.delivered_to, a.id)],
                    })
                )
            ),
    },
    fieldRules: {
        // The server checks the DNS of a domain; a client cannot mark a domain as checked.
        status: serverOnly,
        checks: serverOnly,
        checked_at: serverOnly,
        // A checked domain keeps its name: a new name needs a new check. A new row has the status `pending`.
        name: { write: (row) => eq(row.status, 'pending') },
    },
})

const domain_groups = collection({
    fields: {
        domain: relation('domains', { required: true, onDelete: 'cascade' }),
        group_id: relation('user_groups', { required: true, onDelete: 'cascade' }),
    },
    indexes: [{ fields: ['domain', 'group_id'], unique: true }, { fields: ['group_id'] }],
    rules: {
        read: aMailUser,
        create: manager,
        update: manager,
        delete: manager,
    },
})

const mailboxes = collection({
    fields: {
        // A client can only make a shared mailbox: the server makes the personal ones.
        kind: enumOf(['personal', 'shared'], { required: true, default: 'shared' }),
        name: text(),
        display_name: text(),
        owner: relation('users', { onDelete: 'cascade' }),
        quota_bytes: int(),
        used_bytes: int({ required: true, default: 0 }),
        message_count: int({ required: true, default: 0 }),
    },
    indexes: [{ fields: ['owner'] }],
    rules: {
        // A member, or a manager for a shared mailbox (a personal mailbox stays member-only). [3]
        read: (row) => or(member(row.id), and(manager(), eq(row.kind, 'shared'))),
        create: (row) => and(manager(), eq(row.kind, 'shared')),
        update: manager,
        delete: (row) => and(manager(), eq(row.kind, 'shared')),
    },
    fieldRules: {
        kind: serverOnly,
        owner: serverOnly,
        used_bytes: serverOnly,
        message_count: serverOnly,
    },
})

const members = collection({
    fields: {
        mailbox: relation('mailboxes', { required: true, onDelete: 'cascade' }),
        user: relation('users', { onDelete: 'cascade' }),
        group_id: relation('user_groups', { onDelete: 'cascade' }),
        role: enumOf(['owner', 'member', 'reader'], { required: true }),
    },
    indexes: [{ fields: ['mailbox', 'user', 'group_id'], unique: true }, { fields: ['group_id'] }, { fields: ['user'] }],
    rules: {
        // A member, or a manager for a shared mailbox. [4]
        read: (row) =>
            or(
                member(row.mailbox),
                and(manager(), exists(mailboxes, (b) => and(eq(b.id, row.mailbox), eq(b.kind, 'shared'))))
            ),
        create: (row) => and(or(manager(), owner(row.mailbox)), exactlyOne(row.user, row.group_id)),
        // The last-owner guard (ruling 10). An update runs on the stored row and on the new row, and in an update an
        // `exists` on this collection leaves out the row itself: so another owner row of the mailbox must exist, before
        // and after. The new-row check also stops a move of the row to a mailbox that the caller does not own. Another
        // owner is a row of a group, or of a user who is not deleted: the owner row of a deleted user stays (core spec
        // 6a), but that user can never act. [7]
        update: (row) =>
            and(
                or(manager(), owner(row.mailbox)),
                or(
                    exists(members, (m) => and(eq(m.mailbox, row.mailbox), eq(m.role, 'owner')), {
                        through: [ferrobaseTables.user_groups, (g, m) => eq(g.id, m.group_id)],
                    }),
                    exists(members, (m) => and(eq(m.mailbox, row.mailbox), eq(m.role, 'owner')), {
                        through: [ferrobaseTables.users, (u, m) => and(eq(u.id, m.user), eq(u.deleted, false))],
                    })
                ),
                exactlyOne(row.user, row.group_id)
            ),
        // An owner row is changed to another role first (which needs another owner), then deleted.
        delete: (row) => and(or(manager(), owner(row.mailbox)), ne(row.role, 'owner')),
    },
})

const addresses = collection({
    fields: {
        // Lower case; `*` is the catch-all.
        local_part: text({ required: true }),
        domain: relation('domains', { required: true, onDelete: 'cascade' }),
        mailbox: relation('mailboxes', { onDelete: 'cascade' }),
        group_id: relation('user_groups', { onDelete: 'cascade' }),
        source: enumOf(['manual', 'rule'], { required: true, default: 'manual' }),
        // A closed address takes no mail and sends none, and it keeps its name (G226). It is how an address is
        // removed: a delete would rewrite `delivered_to` of each message that names it. A manager or a shared owner
        // reopens it.
        closed: bool({ required: true, default: false }),
    },
    // `domain` makes the `exists` of `domains.delete` and the domain cascade an index read.
    indexes: [
        { fields: ['local_part', 'domain'], unique: true },
        { fields: ['mailbox'] },
        { fields: ['group_id'] },
        { fields: ['domain'] },
    ],
    rules: {
        read: aMailUser,
        // An owner who is not a manager cannot take the catch-all, a role name or the email name of a user: those
        // addresses get the mail of the domain or of another user.
        create: (row) => and(managerOrSharedOwnerWrites(row), exactlyOne(row.mailbox, row.group_id)),
        // The rows of coverage (`rule`) are the reconciler's (ruling 11): no client changes or deletes one. "Remove
        // address" is this update with `closed = true`; `closed = false` reopens the row.
        update: (row) => and(eq(row.source, 'manual'), managerOrSharedOwnerWrites(row), exactlyOne(row.mailbox, row.group_id)),
        // A delete of an address that a message names is refused: it would rewrite `delivered_to` of each such message
        // (G226). Such an address is closed instead; an address that no message names (a typo) deletes. [5]
        delete: (row) =>
            and(
                eq(row.source, 'manual'),
                or(manager(), sharedOwner(row.mailbox)),
                not(exists(messages, (m) => eq(m.delivered_to, row.id)))
            ),
    },
    fieldRules: {
        // Only the reconciler writes `rule` (ruling 11).
        source: serverOnly,
    },
})

const profiles = collection({
    fields: {
        user: relation('users', { required: true, unique: true, onDelete: 'cascade' }),
        email_name: text({ unique: true }),
        inbox: relation('mailboxes', { onDelete: 'setNull' }),
        default_identity: relation('identities', { onDelete: 'setNull' }),
        notify: enumOf(['all', 'off'], { required: true, default: 'all' }),
    },
    rules: {
        read: (row) => or(eq(row.user, user.id), manager()),
        // The default identity is one of the user's own identities.
        update: (row) =>
            and(
                or(eq(row.user, user.id), manager()),
                or(isNull(row.default_identity), exists(identities, (i) => and(eq(i.id, row.default_identity), eq(i.user, row.user))))
            ),
    },
    fieldRules: {
        user: serverOnly,
        inbox: serverOnly,
        email_name: { write: manager },
        default_identity: { write: (row) => eq(row.user, user.id) },
        notify: { write: (row) => eq(row.user, user.id) },
    },
})

/** The user writes for themself, the address belongs to `mailbox` and is not closed, and the user is a writer of it (not
 * a guest). [7] */
function ownIdentity(row: { user: Operand; address: Operand; mailbox: Operand }) {
    return and(
        eq(row.user, user.id),
        exists(addresses, (a) => and(eq(a.id, row.address), eq(a.mailbox, row.mailbox), eq(a.closed, false))),
        writer(row.mailbox)
    )
}

const identities = collection({
    fields: {
        user: relation('users', { required: true, onDelete: 'cascade' }),
        address: relation('addresses', { required: true, onDelete: 'cascade' }),
        mailbox: relation('mailboxes', { required: true, onDelete: 'cascade' }),
        display_name: text(),
    },
    indexes: [{ fields: ['user', 'address'], unique: true }],
    rules: {
        // A deleted user keeps its row until the purge: `aMailUser` refuses its handle also if a session survives.
        read: (row) => and(eq(row.user, user.id), aMailUser()),
        create: ownIdentity,
        update: ownIdentity,
        // Defense in depth: the read term already hides the row from a user who is no user of mail, so a delete finds
        // no row. This term holds if the read rule changes.
        delete: (row) => and(eq(row.user, user.id), aMailUser()),
    },
})

const folders = collection({
    fields: {
        mailbox: relation('mailboxes', { required: true, onDelete: 'cascade' }),
        name: text({ required: true }),
        special: enumOf(['inbox', 'sent', 'drafts', 'archive', 'junk', 'trash']),
    },
    // The folders are the mailbox's: each member sees the same folders.
    indexes: [
        { fields: ['mailbox', 'name'], unique: true },
        { fields: ['mailbox', 'special'], unique: true },
    ],
    rules: {
        // [3]
        read: (row) => member(row.mailbox),
        // The special folders are the server's (ruling 7). [6]
        create: (row) => and(isNull(row.special), writer(row.mailbox)),
        // A state row and its folder have one mailbox, so a folder that holds state rows keeps its mailbox: on the new
        // row of a move, its state rows are of the old mailbox. (An `exists` condition is only `eq`, so the test is "no
        // state row, or a state row of this mailbox"; the server never files rows of two mailboxes in one folder.) [8]
        update: (row) =>
            and(
                isNull(row.special),
                writer(row.mailbox),
                or(
                    not(exists(states, (s) => eq(s.folder, row.id))),
                    exists(states, (s) => and(eq(s.folder, row.id), eq(s.mailbox, row.mailbox)))
                )
            ),
        // Only an empty folder is deleted: a delete must not take the messages of the other members with it. The
        // `exists` reads every state row (the read rule of `states` does not apply). [7]
        delete: (row) => and(isNull(row.special), writer(row.mailbox), not(exists(states, (s) => eq(s.folder, row.id)))),
    },
    fieldRules: {
        special: serverOnly,
    },
})

const threads = collection({
    fields: {
        mailbox: relation('mailboxes', { required: true, onDelete: 'cascade' }),
        subject: text(),
        snippet: text(),
        latest_at: date(),
        message_count: int({ required: true, default: 0 }),
        has_attachments: bool({ required: true, default: false }),
        participants: text(),
        // The subject of the newest message (the one that sets `snippet`), decoded, in its own case and with its
        // prefixes: at most 1,000 characters. `subject` stays the grouping key. Only the server writes it, at each copy
        // and delete (lane mail-gaps, rulings 17 and 18).
        latest_subject: text(),
        // The senders of the thread: an array of at most 10 `{address, name}` objects, one for each sender address, in
        // the order of `participants`. `name` is the first name that the thread has for the address (at most 100
        // characters), or "" when it has none. Only the server writes it, at each copy and delete (ruling 17).
        senders: json(),
    },
    indexes: [{ fields: ['mailbox', 'latest_at'] }],
    rules: {
        // [3]
        read: (row) => member(row.mailbox),
    },
})

const messages = collection({
    fields: {
        mailbox: relation('mailboxes', { required: true, onDelete: 'cascade' }),
        // Null for a draft: a draft gets no thread until it is sent (the send stores a new `out` row).
        thread: relation('threads', { onDelete: 'cascade' }),
        raw: file({ required: true }),
        size: int({ required: true }),
        direction: enumOf(['in', 'out', 'draft'], { required: true }),
        message_id: text(),
        in_reply_to: text(),
        // `references` is an SQLite keyword (ruling 43).
        reference_ids: text(),
        subject: text(),
        from_name: text(),
        from_address: text(),
        reply_to: text(),
        to_text: text(),
        cc_text: text(),
        date: date(),
        received_at: date({ required: true }),
        snippet: text(),
        has_attachments: bool({ required: true, default: false }),
        parts: json(),
        auth: json(),
        verdict: text(),
        score: real(),
        // The reason codes of the filters (spec 14): at most 16 codes of [a-z0-9_] (1 to 64 characters), one space between.
        reasons: text(),
        envelope_from: text(),
        // The signature key of an inbound copy: the `b=` value (base64) of the verified DKIM signature aligned with the
        // From domain, then `:`, then the SHA-256 (lower-case hex) of the header block. With `message_id` it is the
        // dedupe key of the inbound path (R-MAIL-2). Null when the copy has no such signature.
        dkim_b: text(),
        delivered_to: relation('addresses', { onDelete: 'setNull' }),
        sent_by: relation('users', { onDelete: 'setNull' }),
        html: file(),
        html_version: int(),
        body_text: text(),
        attachment_text: text(),
    },
    indexes: [
        { fields: ['mailbox', 'message_id'] },
        { fields: ['thread', 'date'] },
        { fields: ['mailbox', 'received_at'] },
        { fields: ['raw'] },
        // The `exists` of the address and domain delete rules, and the set-null cascade of an address delete.
        { fields: ['delivered_to'] },
    ],
    search: { fields: ['subject', 'from_address', 'from_name', 'to_text', 'body_text', 'attachment_text'], analyzer: 'words' },
    rules: {
        // Each member reads each message of the mailbox, a draft too. [3]
        read: (row) => member(row.mailbox),
    },
})

const states = collection({
    fields: {
        message: relation('messages', { required: true, onDelete: 'cascade' }),
        // The watched scope of All Mail and Starred (IMAP).
        mailbox: relation('mailboxes', { required: true, onDelete: 'cascade' }),
        // Null exactly for a draft: the server writes it, a draft gets no thread until it is sent, and a thread delete
        // cascades (it never sets null). So a null `thread` is the draft marker of the row.
        thread: relation('threads', { onDelete: 'cascade' }),
        // The watched scope of a real folder and of Drafts (IMAP).
        folder: relation('folders', { required: true, onDelete: 'cascade' }),
        seen: bool({ required: true, default: false }),
        flagged: bool({ required: true, default: false }),
        answered: bool({ required: true, default: false }),
        draft: bool({ required: true, default: false }),
        deleted: bool({ required: true, default: false }),
        // Names with one space between, at most 32. The package (IMAP STORE) holds the cap; a client sync write is not held to
        // it (only by the frame size), so a reader must not assume it: IMAP shows what is stored.
        keywords: text({ required: true, default: '' }),
        received_at: date({ required: true }),
    },
    indexes: [
        { fields: ['message'], unique: true },
        { fields: ['folder', 'received_at'] },
        { fields: ['mailbox', 'received_at'] },
        { fields: ['thread'] },
    ],
    rules: {
        // Each member reads each row, a draft's too. [3]
        read: (row) => member(row.mailbox),
        // A field rule cannot use `exists`, so the folder checks are here (ruling 54). They run on the stored row and on
        // the new row: a writer changes the row; the folder is of the same mailbox; a row that is not a draft does not go
        // into Drafts. [8]
        update: (row) =>
            and(
                writer(row.mailbox),
                exists(folders, (f) => and(eq(f.id, row.folder), eq(f.mailbox, row.mailbox))),
                or(isNull(row.thread), not(exists(folders, (f) => and(eq(f.id, row.folder), eq(f.special, 'drafts')))))
            ),
        // Server code only (lane mail-gaps, ruling 10): the state is shared, so a state delete is a message delete, and
        // only `delete_message` (the routes of G206, IMAP EXPUNGE) also deletes the message row and frees its counted
        // bytes. A client sync delete (session kind `user`, `api_token`, `impersonation`) stays refused. `deleted` must be
        // true, as for an IMAP EXPUNGE, so server code never deletes a state that the user did not mark. [6]
        delete: (row) => and(eq(session.kind, 'server'), writer(row.mailbox), eq(row.deleted, true)),
    },
    fieldRules: {
        // A draft stays in Drafts until it is sent.
        folder: { write: (row) => not(isNull(row.thread)) },
        message: serverOnly,
        mailbox: serverOnly,
        thread: serverOnly,
        received_at: serverOnly,
    },
})

const thread_states = collection({
    fields: {
        thread: relation('threads', { required: true, onDelete: 'cascade' }),
        mailbox: relation('mailboxes', { required: true, onDelete: 'cascade' }),
        latest_at: date(),
        unread: int({ required: true, default: 0 }),
        total: int({ required: true, default: 0 }),
        flagged: int({ required: true, default: 0 }),
        // The special names of the folders that hold the messages of the thread.
        folders: text({ required: true, default: '' }),
    },
    indexes: [
        { fields: ['thread'], unique: true },
        { fields: ['mailbox', 'latest_at'] },
    ],
    rules: {
        // [3]
        read: (row) => member(row.mailbox),
    },
})

const deliveries = collection({
    fields: {
        message: relation('messages', { required: true, onDelete: 'cascade' }),
        mailbox: relation('mailboxes', { required: true, onDelete: 'cascade' }),
        recipient: text({ required: true }),
        status: enumOf(['queued', 'sent', 'delivered', 'deferred', 'bounced', 'complaint', 'refused'], { required: true }),
        // The enhanced status code.
        code: text(),
        // At most 500 characters.
        detail: text(),
        attempts: int({ required: true, default: 0 }),
        next_at: date(),
        updated_at: date(),
    },
    indexes: [{ fields: ['message', 'recipient'], unique: true }, { fields: ['mailbox'] }],
    rules: {
        // [3]
        read: (row) => member(row.mailbox),
    },
})

export default defineSchema({
    domains,
    domain_groups,
    mailboxes,
    members,
    addresses,
    profiles,
    identities,
    folders,
    threads,
    messages,
    states,
    thread_states,
    deliveries,
})
