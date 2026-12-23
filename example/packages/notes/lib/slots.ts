// The type of the slot `notes.cards` (manifest `client.slotTypes`): a card that another package shows on the cards page
// of the notes (`routes/cards.tsx`).
export interface NoteCard {
    readonly title: string
    readonly text: string
}
