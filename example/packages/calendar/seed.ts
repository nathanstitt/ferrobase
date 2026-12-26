import { defineSeed } from '@ferrobase/client/seed'

// The seed of the calendar package (DAV spec section 22), in each environment: Ann and Bob (the same values as in the
// seed of `drive`); Ann's calendars `Work` (Europe/Berlin) and `Home`, with a `reader` membership of Bob in `Home`; Bob's
// calendar `Bob`, with a `writer` membership of Ann.
// - `Work` holds a weekly series on Tuesdays at 09:00 Berlin time from 2026-01-06 to 2026-12-29: it crosses the changes
//   of 2026-03-29 and 2026-10-25, has an EXDATE on 2026-02-03, an override that moves 2026-03-31 to 11:00 and an override
//   of 2026-04-07 with STATUS:CANCELLED. It also holds an all-day event on 2026-05-01 and a task with a DUE.
// - `Home` holds a weekly series in America/New_York that crosses the change of 2026-03-08.
// - `Bob` holds one event.
// The texts are the files of `seed-assets/`. The seed does not run the code of `dav`: each event below states the values
// of its index columns, which are the values that `dav` reads from its text. `ics_mark` is empty, so a first GET finds no
// changed value and gives the stored bytes. `recurrence` is the RRULE as `dav` writes it again (FREQ, UNTIL, COUNT,
// INTERVAL, then the BY parts), and an absent value is null, as `dav` stores it.
// The CPU time of a hook call of this seed, against the record limit of 100 ms (measured 2026-12-24 on a loaded machine,
// 30 runs): p50 0.1 ms and maximum 0.5 ms with a release build, p50 0.7 ms and maximum 1.5 ms with a debug build. Each
// put writes one row, so a smaller batch is not possible.
export default defineSeed(async (ctx) => {
    const ann = await ctx.users.create({ email: 'ann@example.test', name: 'Ann', role: 'member', password: 'seed-password' })
    const bob = await ctx.users.create({ email: 'bob@example.test', name: 'Bob', role: 'member', password: 'seed-password' })

    const work = ctx.id('work')
    const home = ctx.id('home')
    const bobCal = ctx.id('bob_cal')
    // A put runs one at a time: each one waits for the one before it. A calendar comes before its members and events.
    await ctx.put('calendar/calendars', { id: work, owner: ann.id, name: 'Work', color: '#1e66f5', timezone: 'Europe/Berlin', sort: 1 })
    await ctx.put('calendar/calendars', { id: home, owner: ann.id, name: 'Home', color: '#40a02b', timezone: 'America/New_York', sort: 2 })
    await ctx.put('calendar/calendars', { id: bobCal, owner: bob.id, name: 'Bob', color: '#df8e1d', timezone: 'UTC', sort: 1 })
    await ctx.put('calendar/members', { id: ctx.id('home-bob'), calendar: home, user: bob.id, role: 'reader' })
    await ctx.put('calendar/members', { id: ctx.id('bob_cal-ann'), calendar: bobCal, user: ann.id, role: 'writer' })

    // RFC 5545 texts end each line with CRLF. The asset files have LF, so that an editor or git keeps them as they are;
    // the seed stores the CRLF form.
    const ics = async (name: string) => new TextDecoder().decode(await ctx.assets.read(name)).replace(/\r?\n/g, '\r\n')
    const none = { description: null, location: null, timezone: null, recurrence: null, recurrence_end: null, status: null, due: null }
    const event = { kind: 'VEVENT' as const, all_day: false, ics_mark: '', busy_status: null, organizer_email: null, deleted_at: null, ...none }

    await ctx.put('calendar/events', {
        ...event,
        id: ctx.id('series'),
        calendar: work,
        ics: await ics('work-series.ics'),
        dav_name: 'work-series.ics',
        ical_uid: 'work-series@example.test',
        title: 'Team meeting',
        location: 'Room 4',
        // The first instance: 2026-01-06 09:00 to 10:00 CET. The last instance ends 2026-12-29 10:00 CET.
        start: Date.UTC(2026, 0, 6, 8),
        ends: Date.UTC(2026, 0, 6, 9),
        timezone: 'Europe/Berlin',
        recurrence: 'FREQ=WEEKLY;UNTIL=20261229T080000Z;BYDAY=TU',
        recurrence_end: Date.UTC(2026, 11, 29, 9),
    })
    await ctx.put('calendar/events', {
        ...event,
        id: ctx.id('allday'),
        calendar: work,
        ics: await ics('work-allday.ics'),
        dav_name: 'work-allday.ics',
        ical_uid: 'work-allday@example.test',
        title: 'Labour Day',
        start: Date.UTC(2026, 4, 1),
        ends: Date.UTC(2026, 4, 2),
        all_day: true,
        busy_status: 'TRANSPARENT',
    })
    await ctx.put('calendar/events', {
        ...event,
        id: ctx.id('todo'),
        calendar: work,
        ics: await ics('work-todo.ics'),
        dav_name: 'work-todo.ics',
        ical_uid: 'work-todo@example.test',
        kind: 'VTODO',
        title: 'Send the report',
        // A task with a DUE and no DTSTART: its start and its end are the DUE.
        start: Date.UTC(2026, 4, 15, 12),
        ends: Date.UTC(2026, 4, 15, 12),
        due: Date.UTC(2026, 4, 15, 12),
        status: 'NEEDS-ACTION',
    })
    await ctx.put('calendar/events', {
        ...event,
        id: ctx.id('dst_series'),
        calendar: home,
        ics: await ics('home-dst-series.ics'),
        dav_name: 'home-dst-series.ics',
        ical_uid: 'home-dst-series@example.test',
        title: 'Call with New York',
        // The first instance: 2026-03-02 10:00 to 11:00 EST. The fourth and last: 2026-03-23 10:00 to 11:00 EDT.
        start: Date.UTC(2026, 2, 2, 15),
        ends: Date.UTC(2026, 2, 2, 16),
        timezone: 'America/New_York',
        recurrence: 'FREQ=WEEKLY;COUNT=4;BYDAY=MO',
        recurrence_end: Date.UTC(2026, 2, 23, 15),
    })
    await ctx.put('calendar/events', {
        ...event,
        id: ctx.id('bob-event'),
        calendar: bobCal,
        ics: await ics('bob-event.ics'),
        dav_name: 'bob-event.ics',
        ical_uid: 'bob-event@example.test',
        title: 'Bike repair',
        start: Date.UTC(2026, 2, 10, 14),
        ends: Date.UTC(2026, 2, 10, 15),
    })
})
