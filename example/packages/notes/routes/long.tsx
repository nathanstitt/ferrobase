import { useFerrobaseCollection } from '@ferrobase/client/react'
import { useLiveInfiniteQuery } from '@tanstack/react-db'
import { Pressable, StyleSheet, Text, View } from 'react-native'
import schema from '../schema'

// The rows of one page of the list. Eleven pages pass the 1,000 rows of one server window (e2e/long-list.spec.ts).
const PAGE_SIZE = 100

// The notes that the user reads, by title, a page at a time. The list grows with "Load more" and stays live; the
// client serves a list past 1,000 rows from more than one server window.
function useLongList() {
    const notes = useFerrobaseCollection({ package: 'notes', collection: schema.notes })
    const list = useLiveInfiniteQuery(
        (query) =>
            query
                .from({ note: notes })
                .orderBy(({ note }) => note.title)
                .select(({ note }) => ({ id: note.id, title: note.title })),
        { pageSize: PAGE_SIZE }
    )
    const loadMore = () => {
        void list.fetchNextPage()
    }
    return { rows: list.data, loadMore }
}

// A route of the package, mounted at `/notes/long`: an infinite list of the notes.
export default function Long() {
    const { rows, loadMore } = useLongList()
    return (
        <View style={styles.screen} testID="long">
            <Text testID="long-count">{rows.length}</Text>
            <View>
                {rows.map((row, index) => (
                    <Text key={row.id} testID={`long-row-${index}`}>
                        {row.title}
                    </Text>
                ))}
            </View>
            <Pressable testID="long-more" onPress={loadMore}>
                <Text>Load more</Text>
            </Pressable>
        </View>
    )
}

const styles = StyleSheet.create({
    screen: { padding: 16, gap: 8 },
})
