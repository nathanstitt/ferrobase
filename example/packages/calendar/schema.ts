import { and, bool, collection, date, defineSchema, enumOf, eq, exists, int, or, relation, type RuleExpr, text, user } from '@ferrobase/client/schema'

// The calendars of the example app (DAV spec section 22), which the DAV package serves through its `dav.calendars`
// entry. The owner reads and changes a calendar. A member reads it; a member with the role `writer` also creates, changes
// and deletes its events. So the seed has a shared calendar that is read-only and one that a member writes to.
//
// The three collections name each other in their rules. Each rule has the return type `RuleExpr`, so that TypeScript
// does not need the type of one constant to infer the type of the other.

const calendars = collection({
    fields: {
        owner: relation('users', { required: true, onDelete: 'cascade' }),
        name: text({ required: true }),
        description: text(),
        color: text(),
        // An IANA zone name: the zone of a floating time in the calendar.
        timezone: text(),
        sort: int(),
        // The time of a soft delete; empty for a live calendar.
        deleted_at: date(),
    },
    indexes: [{ fields: ['owner'] }],
    rules: {
        read: (calendar): RuleExpr =>
            or(eq(calendar.owner, user.id), exists(members, (member) => and(eq(member.calendar, calendar.id), eq(member.user, user.id)))),
        // On an update both the stored row and the new row must pass (README, "Rules"): the owner cannot give a calendar
        // to another user.
        create: (calendar): RuleExpr => eq(calendar.owner, user.id),
        update: (calendar): RuleExpr => eq(calendar.owner, user.id),
        delete: (calendar): RuleExpr => eq(calendar.owner, user.id),
    },
})

const members = collection({
    fields: {
        calendar: relation('calendars', { required: true, onDelete: 'cascade' }),
        user: relation('users', { required: true, onDelete: 'cascade' }),
        role: enumOf(['reader', 'writer'], { required: true }),
        // The member's own color of the calendar (the `calendar-color` that DAV gives to this member).
        color: text(),
    },
    indexes: [{ fields: ['calendar', 'user'], unique: true }, { fields: ['user'] }],
    rules: {
        // The member and the owner of the calendar read the row. Only the owner adds and removes members.
        read: (member): RuleExpr =>
            or(eq(member.user, user.id), exists(calendars, (calendar) => and(eq(calendar.id, member.calendar), eq(calendar.owner, user.id)))),
        create: (member): RuleExpr => exists(calendars, (calendar) => and(eq(calendar.id, member.calendar), eq(calendar.owner, user.id))),
        // A member changes the own row too, for the own color. The guard of server/index.ts keeps `calendar` and `user`
        // and lets only the owner of the calendar change `role`.
        update: (member): RuleExpr =>
            or(eq(member.user, user.id), exists(calendars, (calendar) => and(eq(calendar.id, member.calendar), eq(calendar.owner, user.id)))),
        delete: (member): RuleExpr => exists(calendars, (calendar) => and(eq(calendar.id, member.calendar), eq(calendar.owner, user.id))),
    },
})

const events = collection({
    fields: {
        calendar: relation('calendars', { required: true, onDelete: 'cascade' }),
        // The raw `.ics` text that a DAV client stored; empty for an event that the web app made.
        ics: text(),
        // The mark of the index values that the raw text holds (DAV spec 16.2): empty when no write changed them.
        ics_mark: text(),
        // The resource name that the DAV client chose (`<name>.ics`).
        dav_name: text(),
        // The index columns: DAV fills them from the text, and the web app reads and writes them.
        ical_uid: text({ required: true }),
        kind: enumOf(['VEVENT', 'VTODO'], { required: true }),
        title: text(),
        description: text(),
        location: text(),
        start: date({ required: true }),
        // The end of the first instance. Not `end`: the schema refuses a field name that is an SQLite keyword.
        ends: date({ required: true }),
        all_day: bool({ required: true }),
        timezone: text(),
        recurrence: text(),
        // The end of the last instance of a series; empty for a series with no end.
        recurrence_end: date(),
        status: text(),
        due: date(),
        busy_status: text(),
        organizer_email: text(),
        // The time of the last write; the server code sets it.
        updated: date(),
        deleted_at: date(),
    },
    indexes: [{ fields: ['calendar', 'start'] }, { fields: ['calendar', 'dav_name'], unique: true }, { fields: ['calendar', 'ical_uid'] }],
    rules: {
        // The owner of the calendar and each member read an event. The owner and a member with the role `writer` write
        // it. On an update both the stored row and the new row must pass: an event cannot move into a calendar that the
        // user cannot write to.
        read: (event): RuleExpr =>
            or(
                exists(calendars, (calendar) => and(eq(calendar.id, event.calendar), eq(calendar.owner, user.id))),
                exists(members, (member) => and(eq(member.calendar, event.calendar), eq(member.user, user.id)))
            ),
        create: (event): RuleExpr =>
            or(
                exists(calendars, (calendar) => and(eq(calendar.id, event.calendar), eq(calendar.owner, user.id))),
                exists(members, (member) => and(eq(member.calendar, event.calendar), eq(member.user, user.id), eq(member.role, 'writer')))
            ),
        update: (event): RuleExpr =>
            or(
                exists(calendars, (calendar) => and(eq(calendar.id, event.calendar), eq(calendar.owner, user.id))),
                exists(members, (member) => and(eq(member.calendar, event.calendar), eq(member.user, user.id), eq(member.role, 'writer')))
            ),
        delete: (event): RuleExpr =>
            or(
                exists(calendars, (calendar) => and(eq(calendar.id, event.calendar), eq(calendar.owner, user.id))),
                exists(members, (member) => and(eq(member.calendar, event.calendar), eq(member.user, user.id), eq(member.role, 'writer')))
            ),
    },
})

export default defineSchema({ calendars, members, events })
