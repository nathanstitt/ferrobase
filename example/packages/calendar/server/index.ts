import { hooks, registries, reject } from 'ferrobase:server'

// The entry of the DAV package: it serves the rows of `calendar/calendars` as CalDAV calendars and the rows of
// `calendar/events` as their events and tasks, at `/dav/calendars/...` and at the alias `/calendar` (DAV spec sections
// 9.2 and 22). The index columns of an event are the values that DAV reads from its text; the web screen reads them.
registries.provide('dav.calendars', {
    name: 'calendar',
    aliases: ['/calendar'],
    schedulingDefault: true,
    parent: {
        collection: 'calendar/calendars',
        owner: 'owner',
        members: { collection: 'calendar/members', parent: 'calendar', user: 'user', color: 'color' },
        name: 'name',
        description: 'description',
        color: 'color',
        timezone: 'timezone',
        order: 'sort',
        deletedAt: 'deleted_at',
    },
    objects: {
        collection: 'calendar/events',
        parent: 'calendar',
        raw: 'ics',
        mark: 'ics_mark',
        href: 'dav_name',
        deletedAt: 'deleted_at',
        modified: 'updated',
        index: {
            uid: 'ical_uid',
            component: 'kind',
            summary: 'title',
            description: 'description',
            location: 'location',
            start: 'start',
            end: 'ends',
            allDay: 'all_day',
            tz: 'timezone',
            rrule: 'recurrence',
            recurrenceEnd: 'recurrence_end',
            status: 'status',
            due: 'due',
            transp: 'busy_status',
            organizer: 'organizer_email',
        },
    },
    components: ['VEVENT', 'VTODO'],
})

// The time of the last write of an event (the `DTSTAMP` of a text that DAV builds from the index).
hooks.before('calendar/events', 'create', ({ record }) => {
    record.updated = Date.now()
})

hooks.before('calendar/events', 'update', ({ record }) => {
    record.updated = Date.now()
})

// A member may change the own members row (its color), but only the owner of the calendar changes the calendar, the
// user and the role of a membership. Else a `reader` could make itself a `writer`, or move its row to another calendar.
// The rules cannot say this: a field rule has no `exists`.
hooks.guard('calendar/members', 'update', async ({ user, values, old, db }) => {
    if (old === null) return
    const changed = (['calendar', 'user', 'role'] as const).filter((field) => values[field] !== undefined && values[field] !== old[field])
    if (changed.length === 0) return
    const calendar = await db.get('calendar/calendars', old.calendar)
    if (calendar === null || calendar.owner !== user.id) {
        throw reject('calendar_member_owner_only', 'Only the owner of the calendar changes this value', { field: changed[0] })
    }
})
