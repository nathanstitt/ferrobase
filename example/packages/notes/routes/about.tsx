import { useFerrobase, useFerrobaseCollection } from '@ferrobase/client/react'
import { eq, useLiveQuery } from '@tanstack/react-db'
import { StyleSheet, Text, View } from 'react-native'
import schema from '../schema'

// A route of the package, mounted at `/notes/about`. It reads the notes through the provider of the shell, so it uses
// the same collection instance as the shell's notes page (4e ruling 26).
function useOwnTitles(): string {
    const { userId } = useFerrobase()
    const notes = useFerrobaseCollection({ package: 'notes', collection: schema.notes })
    const { data } = useLiveQuery((query) =>
        query
            .from({ note: notes })
            .where(({ note }) => eq(note.owner, userId))
            .orderBy(({ note }) => note.title)
            .select(({ note }) => ({ id: note.id, title: note.title }))
    )
    return data.map((note) => note.title).join(', ')
}

export default function About() {
    const titles = useOwnTitles()
    return (
        <View style={styles.screen} testID="notes-about">
            <Text style={styles.heading}>About the notes package</Text>
            <Text testID="notes-about-titles">{titles}</Text>
        </View>
    )
}

const styles = StyleSheet.create({
    screen: { padding: 16, gap: 8 },
    heading: { fontSize: 20, fontWeight: '600' },
})
