import { eq, useLiveQuery } from '@tanstack/react-db'
import { useState } from 'react'
import { Pressable, StyleSheet, Switch, Text, TextInput, View } from 'react-native'
import { type Note, notesCollection, userId, usersCollection } from '../lib/db'

// The user's own `users` row holds the role. Until it has loaded, the user is not an admin, so no extra delete buttons show.
function useCurrentUser() {
    const { data: users } = useLiveQuery((query) => query.from({ user: usersCollection }).where(({ user }) => eq(user.id, userId)))
    const isAdmin = users[0]?.role === 'admin'
    return { isAdmin }
}

function useNotes() {
    const { isAdmin } = useCurrentUser()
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

    return { notes, isReady, isAdmin, title, setTitle, isPrivate, setIsPrivate, error, hasError, addNote, deleteNote, togglePrivate }
}

interface NoteRowProps {
    note: Note
    isAdmin: boolean
    onDelete: (id: string) => void
    onTogglePrivate: (note: Note) => void
}

// The buttons follow the rules of the notes schema: the owner changes a note; the owner or an admin deletes it.
function NoteRow({ note, isAdmin, onDelete, onTogglePrivate }: NoteRowProps) {
    const isMine = note.owner === userId
    const canDelete = isMine || isAdmin
    const toggleLabel = note.private ? 'Make public' : 'Make private'
    return (
        <View style={styles.row} testID={`note-row-${note.id}`}>
            <Text style={styles.rowTitle} testID={`note-title-${note.id}`}>
                {note.title}
            </Text>
            <View style={styles.actions}>
                <ToggleButton isVisible={isMine} id={note.id} label={toggleLabel} onPress={() => onTogglePrivate(note)} />
                <DeleteButton isVisible={canDelete} id={note.id} onPress={() => onDelete(note.id)} />
            </View>
        </View>
    )
}

interface ToggleButtonProps {
    isVisible: boolean
    id: string
    label: string
    onPress: () => void
}

function ToggleButton({ isVisible, id, label, onPress }: ToggleButtonProps) {
    if (!isVisible) return null
    return (
        <Pressable style={styles.button} onPress={onPress} testID={`note-toggle-private-${id}`}>
            <Text>{label}</Text>
        </Pressable>
    )
}

interface DeleteButtonProps {
    isVisible: boolean
    id: string
    onPress: () => void
}

function DeleteButton({ isVisible, id, onPress }: DeleteButtonProps) {
    if (!isVisible) return null
    return (
        <Pressable style={styles.button} onPress={onPress} testID={`note-delete-${id}`}>
            <Text>Delete</Text>
        </Pressable>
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
    const { notes, isReady, isAdmin, title, setTitle, isPrivate, setIsPrivate, error, hasError, addNote, deleteNote, togglePrivate } = useNotes()
    const rows = notes.map((note) => <NoteRow key={note.id} note={note} isAdmin={isAdmin} onDelete={deleteNote} onTogglePrivate={togglePrivate} />)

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
