import { useFerrobaseCollection } from '@ferrobase/client/react'
import { useLiveQuery } from '@tanstack/react-db'
import { useParams } from 'one'
import { StyleSheet, Text, View } from 'react-native'
import schema from '../schema'

const DAY_MS = 24 * 60 * 60 * 1000
const RANGE_DAYS = 30

// The first moment of the list: the date of the query parameter `from` (`YYYY-MM-DD`, UTC), else now. A test gives the
// date, so that the list of the fixed seed dates does not depend on the clock.
function useRangeStart(): number {
    const { from } = useParams<{ from?: string }>()
    const given = from === undefined ? Number.NaN : Date.parse(`${from}T00:00:00Z`)
    return Number.isNaN(given) ? Date.now() : given
}

// The events of the user (the rows of `calendar/events` that the rules let the user read) that touch the 30 days from
// `start`, read from the index columns. A series is in the list when its first instance starts before the end of the
// range and its last instance ends after the start (a series with no end: always). The list shows each event once, at
// the start of its first instance, not each instance. The example has few rows: the filter runs on the client.
function useEvents(start: number) {
    const events = useFerrobaseCollection({ package: 'calendar', collection: schema.events })
    const calendars = useFerrobaseCollection({ package: 'calendar', collection: schema.calendars })
    const { data: rows } = useLiveQuery((query) =>
        query
            .from({ event: events })
            .orderBy(({ event }) => event.start)
            .select(({ event }) => ({
                id: event.id,
                title: event.title,
                start: event.start,
                end: event.ends,
                calendar: event.calendar,
                series: event.recurrence,
                lastEnd: event.recurrence_end,
                deletedAt: event.deleted_at,
            }))
    )
    const { data: names } = useLiveQuery((query) =>
        query
            .from({ calendar: calendars })
            .select(({ calendar }) => ({ id: calendar.id, name: calendar.name, deletedAt: calendar.deleted_at }))
    )
    // Only the live calendars: the events of a soft-deleted calendar are not shown.
    const nameOf = new Map(names.filter((calendar) => calendar.deletedAt == null).map((calendar) => [calendar.id, calendar.name]))
    const rangeEnd = start + RANGE_DAYS * DAY_MS
    return rows
        .filter((row) => row.deletedAt == null && nameOf.has(row.calendar) && row.start < rangeEnd && lastEndOf(row) >= start)
        .map((row) => ({ id: row.id, title: row.title ?? '(no title)', start: new Date(row.start).toISOString(), calendar: nameOf.get(row.calendar) ?? '' }))
}

// The end of the last instance of an event: its `end`, the `recurrence_end` of a series, or no limit for a series with
// no end.
function lastEndOf(row: { end: number; series?: string | null; lastEnd?: number | null }): number {
    if (row.series == null || row.series === '') return row.end
    return row.lastEnd ?? Number.POSITIVE_INFINITY
}

export default function CalendarIndex() {
    const start = useRangeStart()
    const events = useEvents(start)
    return (
        <View style={styles.screen} testID="calendar-events">
            <Text style={styles.heading}>Calendar</Text>
            {events.map((event) => (
                <View key={event.id} style={styles.row} testID="calendar-event">
                    <Text testID="calendar-event-title">{event.title}</Text>
                    <Text testID="calendar-event-start">{event.start}</Text>
                    <Text testID="calendar-event-calendar">{event.calendar}</Text>
                </View>
            ))}
        </View>
    )
}

const styles = StyleSheet.create({
    screen: { padding: 16, gap: 8 },
    heading: { fontSize: 20, fontWeight: '600' },
    row: { flexDirection: 'row', justifyContent: 'space-between', gap: 8 },
})
