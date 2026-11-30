import { useLiveQuery } from '@tanstack/react-db'
import { useState } from 'react'
import { Pressable, StyleSheet, Switch, Text, TextInput, View } from 'react-native'
import { type Note, notesCollection, userId } from '../lib/db'

function useNotes() {
    const { data: notes, isReady } = useLiveQuery((query) => query.from({ note: notesCollection }).orderBy(({ note }) => note.title))
    const [title, setTitle] = useState('')
    const [isPrivate, setIsPrivate] = useState(false)
    const [error, setError] = useState('')
    const hasError = error !== ''

    // Optimistic changes revert when the server rejects them; the rejection is the message to show.
    const settle = async (transaction: { isPersisted: { promise: Promise<unknown> } }) => {
        try {
            await transaction.isPersisted.promise
            setError('')
        } catch (caught) {
            setError(caught instanceof Error ? caught.message : String(caught))
        }
    }

    const addNote = async () => {
        const transaction = notesCollection.insert({ id: crypto.randomUUID(), title, private: isPrivate, owner: userId })
        setTitle('')
        setIsPrivate(false)
        await settle(transaction)
    }
    const deleteNote = (id: string) => settle(notesCollection.delete(id))
    const togglePrivate = (note: Note) =>
        settle(
            notesCollection.update(note.id, (draft) => {
                draft.private = !note.private
            })
        )

    return { notes, isReady, title, setTitle, isPrivate, setIsPrivate, error, hasError, addNote, deleteNote, togglePrivate }
}

interface NoteRowProps {
    note: Note
    onDelete: (id: string) => void
    onTogglePrivate: (note: Note) => void
}

function NoteRow({ note, onDelete, onTogglePrivate }: NoteRowProps) {
    const isMine = note.owner === userId
    const toggleLabel = note.private ? 'Make public' : 'Make private'
    return (
        <View style={styles.row} testID={`note-row-${note.id}`}>
            <Text style={styles.rowTitle} testID={`note-title-${note.id}`}>
                {note.title}
            </Text>
            <OwnerActions
                isVisible={isMine}
                toggleLabel={toggleLabel}
                onToggle={() => onTogglePrivate(note)}
                onDelete={() => onDelete(note.id)}
                id={note.id}
            />
        </View>
    )
}

interface OwnerActionsProps {
    isVisible: boolean
    id: string
    toggleLabel: string
    onToggle: () => void
    onDelete: () => void
}

function OwnerActions({ isVisible, id, toggleLabel, onToggle, onDelete }: OwnerActionsProps) {
    if (!isVisible) return null
    return (
        <View style={styles.actions}>
            <Pressable style={styles.button} onPress={onToggle} testID={`note-toggle-private-${id}`}>
                <Text>{toggleLabel}</Text>
            </Pressable>
            <Pressable style={styles.button} onPress={onDelete} testID={`note-delete-${id}`}>
                <Text>Delete</Text>
            </Pressable>
        </View>
    )
}

interface ErrorLineProps {
    isVisible: boolean
    message: string
}

function ErrorLine({ isVisible, message }: ErrorLineProps) {
    if (!isVisible) return null
    return (
        <Text style={styles.error} testID="note-error">
            {message}
        </Text>
    )
}

interface NotesCountProps {
    isVisible: boolean
    count: number
}

// Shown only once the first sync has loaded, so a test that waits for it waits for the list.
function NotesCount({ isVisible, count }: NotesCountProps) {
    if (!isVisible) return null
    return <Text testID="notes-count">{count}</Text>
}

export default function NotesScreen() {
    const { notes, isReady, title, setTitle, isPrivate, setIsPrivate, error, hasError, addNote, deleteNote, togglePrivate } = useNotes()
    const rows = notes.map((note) => <NoteRow key={note.id} note={note} onDelete={deleteNote} onTogglePrivate={togglePrivate} />)

    return (
        <View style={styles.screen}>
            <Text style={styles.heading}>Notes</Text>
            <View style={styles.form}>
                <TextInput style={styles.input} value={title} onChangeText={setTitle} placeholder="Title" testID="note-title-input" />
                <Text>Private</Text>
                <Switch value={isPrivate} onValueChange={setIsPrivate} testID="note-private-switch" />
                <Pressable style={styles.button} onPress={addNote} testID="note-add">
                    <Text>Add</Text>
                </Pressable>
            </View>
            <ErrorLine isVisible={hasError} message={error} />
            <NotesCount isVisible={isReady} count={notes.length} />
            {rows}
        </View>
    )
}

const styles = StyleSheet.create({
    screen: { padding: 16, gap: 8, maxWidth: 640 },
    heading: { fontSize: 24, fontWeight: '600' },
    form: { flexDirection: 'row', alignItems: 'center', gap: 8 },
    input: { flex: 1, borderWidth: 1, borderColor: '#999', padding: 8 },
    button: { borderWidth: 1, borderColor: '#999', paddingVertical: 6, paddingHorizontal: 10 },
    error: { color: '#b00020' },
    row: { flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', paddingVertical: 4 },
    rowTitle: { flex: 1 },
    actions: { flexDirection: 'row', gap: 8 },
})
