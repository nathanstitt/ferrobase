import { useFerrobase, useFerrobaseCollection } from '@ferrobase/client/react'
import { eq, useLiveQuery } from '@tanstack/react-db'
import { StyleSheet, Text, View } from 'react-native'
// The package imports its own file by its own npm name (spec 14.4.2); `drive` imports the same module as a peer entry.
import { normalizeEmoji } from '@ferrobase-example/notes/lib/emoji/normalize'
import schema from '../schema'

// The reaction of the screen, in the canonical form that the server routes give too.
const REACTION = normalizeEmoji('❤') ?? ''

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
            <Text testID="notes-about-reaction">{REACTION}</Text>
        </View>
    )
}

const styles = StyleSheet.create({
    screen: { padding: 16, gap: 8 },
    heading: { fontSize: 20, fontWeight: '600' },
})
