import { newId } from '@ferrobase/client'
import { eq, useLiveQuery } from '@tanstack/react-db'
import { useMemo, useState, useSyncExternalStore } from 'react'
import { Pressable, StyleSheet, Switch, Text, TextInput, View } from 'react-native'
import { createSettle } from '../lib/settle'
import { type Note, notesCollection, publicCountCollection, userId, usersCollection } from '../lib/db'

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

    // Optimistic changes revert when the server rejects them; the rejection is the message to show. A late success of an
    // older write does not clear a newer rejection (see `createSettle`).
    const settle = useMemo(() => createSettle(setError), [])

    const addNote = async () => {
        const transaction = notesCollection.insert({ id: newId(), title, private: isPrivate, owner: userId })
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

// The first five notes by title: an ordered and limited live query, which the server serves as a window.
function useFirstFive() {
    const { data } = useLiveQuery((query) =>
        query
            .from({ note: notesCollection })
            .orderBy(({ note }) => note.title)
            .limit(5)
    )
    return data
}

interface FirstFiveProps {
    notes: Note[]
}

function FirstFive({ notes }: FirstFiveProps) {
    const rows = notes.map((note) => (
        <Text key={note.id} testID={`first-five-row-${note.id}`}>
            {note.title}
        </Text>
    ))
    return (
        <View style={styles.firstFive} testID="first-five">
            <Text style={styles.subheading}>First five</Text>
            {rows}
        </View>
    )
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

// A sync problem after the first load: the server ended a subscription (for example `too_many_rows`). The
// rows stay and the collection's status stays `ready`; the problem is in `health.failureReason`, and it
// clears when the problem ends.
function useSyncProblem(): string {
    return useSyncExternalStore(
        (changed) => notesCollection.on('health:change', changed),
        () => {
            const cause = notesCollection.health.failureReason?.cause
            if (cause === undefined) return ''
            return cause instanceof Error ? cause.message : String(cause)
        }
    )
}

interface SyncProblemProps {
    message: string
}

function SyncProblem({ message }: SyncProblemProps) {
    if (message === '') return null
    return (
        <Text style={styles.error} testID="sync-problem">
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

// The first row of the aggregate is the only one: the aggregate has no group field. It stays hidden until the first
// answer of the server, so a test that waits for the text never reads a count that is not the server's.
function usePublicCount() {
    const { data, isReady } = useLiveQuery((query) => query.from({ count: publicCountCollection }))
    return { isReady, total: data[0]?.total ?? 0 }
}

// A problem of the count: a refusal of its first answer (status `error`, the error in `health.error`), or an error that
// ended it after its first answer (`health.failureReason`; the last count stays). Without it a count in error would
// show nothing for ever.
function useCountProblem(): string {
    return useSyncExternalStore(
        (changed) => {
            const offStatus = publicCountCollection.on('status:change', changed)
            const offHealth = publicCountCollection.on('health:change', changed)
            return () => {
                offStatus()
                offHealth()
            }
        },
        () => {
            const { error, failureReason } = publicCountCollection.health
            const cause = error ?? failureReason?.cause
            if (cause === undefined || cause === null) return ''
            return cause instanceof Error ? cause.message : String(cause)
        }
    )
}

interface PublicCountProps {
    isVisible: boolean
    total: number
}

function PublicCount({ isVisible, total }: PublicCountProps) {
    if (!isVisible) return null
    return <Text testID="public-count">Public notes: {total}</Text>
}

export default function NotesScreen() {
    const { notes, isReady, isAdmin, title, setTitle, isPrivate, setIsPrivate, error, hasError, addNote, deleteNote, togglePrivate } = useNotes()
    const firstFive = useFirstFive()
    const syncProblem = useSyncProblem()
    const publicCount = usePublicCount()
    const countProblem = useCountProblem()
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
            <SyncProblem message={syncProblem} />
            <SyncProblem message={countProblem} />
            <FirstFive notes={firstFive} />
            <PublicCount isVisible={publicCount.isReady} total={publicCount.total} />
            <NotesCount isVisible={isReady} count={notes.length} />
            {rows}
        </View>
    )
}

const styles = StyleSheet.create({
    screen: { padding: 16, gap: 8, maxWidth: 640 },
    heading: { fontSize: 24, fontWeight: '600' },
    subheading: { fontSize: 18, fontWeight: '600' },
    firstFive: { gap: 4, paddingVertical: 8 },
    form: { flexDirection: 'row', alignItems: 'center', gap: 8 },
    input: { flex: 1, borderWidth: 1, borderColor: '#999', padding: 8 },
    button: { borderWidth: 1, borderColor: '#999', paddingVertical: 6, paddingHorizontal: 10 },
    error: { color: '#b00020' },
    row: { flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', paddingVertical: 4 },
    rowTitle: { flex: 1 },
    actions: { flexDirection: 'row', gap: 8 },
})
