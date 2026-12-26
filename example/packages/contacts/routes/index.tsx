import { useFerrobaseCollection } from '@ferrobase/client/react'
import { useLiveQuery } from '@tanstack/react-db'
import { StyleSheet, Text, View } from 'react-native'
import schema from '../schema'

// The cards of the user (the rows of `contacts/cards` that the rules let the user read), read from the index columns,
// in the order of their names. The example has few rows: the filter runs on the client.
function useCards() {
    const cards = useFerrobaseCollection({ package: 'contacts', collection: schema.cards })
    const books = useFerrobaseCollection({ package: 'contacts', collection: schema.books })
    const { data: rows } = useLiveQuery((query) =>
        query
            .from({ card: cards })
            .orderBy(({ card }) => card.full_name)
            .select(({ card }) => ({
                id: card.id,
                name: card.full_name,
                email: card.email,
                book: card.book,
                deletedAt: card.deleted_at,
            }))
    )
    const { data: names } = useLiveQuery((query) =>
        query.from({ book: books }).select(({ book }) => ({ id: book.id, name: book.name, deletedAt: book.deleted_at }))
    )
    // Only the live books: the cards of a soft-deleted book are not shown.
    const nameOf = new Map(names.filter((book) => book.deletedAt == null).map((book) => [book.id, book.name]))
    return rows
        .filter((row) => row.deletedAt == null && nameOf.has(row.book))
        .map((row) => ({ id: row.id, name: row.name ?? '(no name)', email: row.email ?? '', book: nameOf.get(row.book) ?? '' }))
}

export default function ContactsIndex() {
    const cards = useCards()
    return (
        <View style={styles.screen} testID="contacts-cards">
            <Text style={styles.heading}>Contacts</Text>
            {cards.map((card) => (
                <View key={card.id} style={styles.row} testID="contacts-card">
                    <Text testID="contacts-card-name">{card.name}</Text>
                    <Text testID="contacts-card-email">{card.email}</Text>
                    <Text testID="contacts-card-book">{card.book}</Text>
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
