import { slot } from 'ferrobase:packages'
import { Suspense, use } from 'react'
import { StyleSheet, Text, View } from 'react-native'
import type { NoteCard } from '../lib/slots'

type Card = NoteCard & { key: string }

// The cards of the slot `notes.cards`, loaded one time: each entry is a lazy import, and a new promise at a render would
// suspend again.
let cards: Promise<Card[]> | undefined

function loadCards(): Promise<Card[]> {
    cards ??= Promise.all(
        slot('notes.cards').map(async (entry, index) => ({ ...(await entry.load()).default, key: `${entry.package}-${index}` }))
    )
    return cards
}

function CardList() {
    const list = use(loadCards())
    return (
        <View style={styles.list}>
            {list.map((card) => (
                <View key={card.key} testID={`notes-card-${card.key}`}>
                    <Text style={styles.title}>{card.title}</Text>
                    <Text>{card.text}</Text>
                </View>
            ))}
        </View>
    )
}

// A route of the package, mounted at `/notes/cards`: the cards that other packages give to the slot `notes.cards`.
export default function Cards() {
    return (
        <View style={styles.screen} testID="notes-cards">
            <Text style={styles.heading}>Cards</Text>
            <Suspense fallback={<Text>Loading</Text>}>
                <CardList />
            </Suspense>
        </View>
    )
}

const styles = StyleSheet.create({
    screen: { padding: 16, gap: 8 },
    heading: { fontSize: 20, fontWeight: '600' },
    list: { gap: 8 },
    title: { fontWeight: '600' },
})
