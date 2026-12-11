import { newId } from '@ferrobase/client'
import { eq, useLiveQuery } from '@tanstack/react-db'
import { useMemo, useState, useSyncExternalStore } from 'react'
import { Pressable, StyleSheet, Switch, Text, TextInput, View } from 'react-native'
import { createSettle, type Outcome, type Settleable } from '../lib/settle'
import { authorsCollection, type Note, notesCollection, publicCountCollection, userId, usersCollection } from '../lib/db'

// The user's own `users` row holds the role. Until it has loaded, the user is not an admin, so no extra delete buttons show.
function useCurrentUser() {
    const { data: users } = useLiveQuery((query) => query.from({ user: usersCollection }).where(({ user }) => eq(user.id, userId)))
    const isAdmin = users[0]?.role === 'admin'
    return { isAdmin }
}

/** A note of the list, with the name of its author (undefined when the note has no author, or its author has no row). */
type ListedNote = Note & { authorName: string | undefined }

// The user's own author row (its id is the user id). The name form shows only after this query has loaded, so that a
// save never inserts a second row for a user who has one.
function useAuthor(settle: (transaction: Settleable) => Promise<void>) {
    const { data: authors, isReady } = useLiveQuery((query) => query.from({ author: authorsCollection }).where(({ author }) => eq(author.id, userId)))
    const hasAuthor = authors.length > 0
    // The server code keeps the count (its `beforeCommit` hook on notes); the page only reads it.
    const noteCount = authors[0]?.note_count ?? 0
    const [name, setName] = useState('')

    const saveName = () => {
        if (hasAuthor) {
            return settle(
                authorsCollection.update(userId, (draft) => {
                    draft.name = name
                })
            )
        }
        return settle(authorsCollection.insert({ id: userId, name, user: userId }))
    }
    // Deleting the author row takes the name off every note that showed it: the server sets their `author` to null.
    const deleteName = () => settle(authorsCollection.delete(userId))

    return { isReady, hasAuthor, noteCount, name, setName, saveName, deleteName }
}

function useNotes() {
    const { isAdmin } = useCurrentUser()
    const [outcome, setOutcome] = useState<Outcome>({ message: '' })
    // A rejection that names the title shows under the title input; each other one shows on the error line.
    const titleError = outcome.field === 'title' ? outcome.message : ''
    const error = outcome.field === 'title' ? '' : outcome.message
    const hasError = error !== ''

    // Optimistic changes revert when the server rejects them; the rejection is the message to show. A late success of an
    // older write does not clear a newer rejection (see `createSettle`).
    const settle = useMemo(() => createSettle(setOutcome), [])
    const author = useAuthor(settle)

    // The view asks the server for the author of each note with the notes (`expand`, a prefetch). The client keeps the
    // author rows live through a key subscription of `authorsCollection` (the `author` values of the notes), and the
    // join's loads of `authorsCollection` go to the same key subscription: no subscription of their own. A `left` join
    // keeps a note with no author; an `inner` join could load every author row.
    const { data: notes, isReady } = useLiveQuery((query) =>
        query
            .from({ note: notesCollection.fetchRelations('author') })
            .join({ author: authorsCollection }, ({ note, author }) => eq(note.author, author.id), 'left')
            .orderBy(({ note }) => note.title)
            .select(({ note, author }) => ({ ...note, authorName: author?.name }))
    )
    const [title, setTitle] = useState('')
    const [isPrivate, setIsPrivate] = useState(false)

    // A new note shows the user's name when the user has an author row.
    const addNote = async () => {
        const noteAuthor = author.hasAuthor ? userId : null
        const transaction = notesCollection.insert({ id: newId(), title, private: isPrivate, owner: userId, author: noteAuthor })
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
    // Sign a note with the user's own author row, or take the author away.
    const toggleSigned = (note: Note) =>
        settle(
            notesCollection.update(note.id, (draft) => {
                draft.author = note.author === userId ? null : userId
            })
        )

    return { notes, isReady, isAdmin, author, title, setTitle, isPrivate, setIsPrivate, error, hasError, titleError, addNote, deleteNote, togglePrivate, toggleSigned }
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
    note: ListedNote
    isAdmin: boolean
    hasAuthor: boolean
    onDelete: (id: string) => void
    onTogglePrivate: (note: Note) => void
    onToggleSigned: (note: Note) => void
}

// The buttons follow the rules of the notes schema: the owner changes a note; the owner or an admin deletes it.
function NoteRow({ note, isAdmin, hasAuthor, onDelete, onTogglePrivate, onToggleSigned }: NoteRowProps) {
    const isMine = note.owner === userId
    const canDelete = isMine || isAdmin
    const toggleLabel = note.private ? 'Make public' : 'Make private'
    const signLabel = note.author === userId ? 'Unsign' : 'Sign'
    return (
        <View style={styles.row} testID={`note-row-${note.id}`}>
            <Text style={styles.rowTitle} testID={`note-title-${note.id}`}>
                {note.title}
            </Text>
            <AuthorName id={note.id} name={note.authorName} />
            <View style={styles.actions}>
                <ToggleButton isVisible={isMine && hasAuthor} id={note.id} kind="sign" label={signLabel} onPress={() => onToggleSigned(note)} />
                <ToggleButton isVisible={isMine} id={note.id} kind="private" label={toggleLabel} onPress={() => onTogglePrivate(note)} />
                <DeleteButton isVisible={canDelete} id={note.id} onPress={() => onDelete(note.id)} />
            </View>
        </View>
    )
}

interface AuthorNameProps {
    id: string
    name: string | undefined
}

function AuthorName({ id, name }: AuthorNameProps) {
    if (name === undefined) return null
    return <Text testID={`note-author-${id}`}>by {name}</Text>
}

interface ToggleButtonProps {
    isVisible: boolean
    id: string
    kind: 'private' | 'sign'
    label: string
    onPress: () => void
}

function ToggleButton({ isVisible, id, kind, label, onPress }: ToggleButtonProps) {
    if (!isVisible) return null
    return (
        <Pressable style={styles.button} onPress={onPress} testID={`note-toggle-${kind}-${id}`}>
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

interface AuthorFormProps {
    isVisible: boolean
    hasAuthor: boolean
    noteCount: number
    name: string
    onChangeName: (name: string) => void
    onSave: () => void
    onDelete: () => void
}

// "Your name": saves the user's author row (an insert the first time, then an update), or deletes it.
function AuthorForm({ isVisible, hasAuthor, noteCount, name, onChangeName, onSave, onDelete }: AuthorFormProps) {
    if (!isVisible) return null
    return (
        <View style={styles.form}>
            <TextInput style={styles.input} value={name} onChangeText={onChangeName} placeholder="Your name" testID="author-name" />
            <Pressable style={styles.button} onPress={onSave} testID="author-save">
                <Text>Save name</Text>
            </Pressable>
            <DeleteNameButton isVisible={hasAuthor} onPress={onDelete} />
            <AuthorNoteCount isVisible={hasAuthor} count={noteCount} />
        </View>
    )
}

interface AuthorNoteCountProps {
    isVisible: boolean
    count: number
}

// The notes that show the user's name.
function AuthorNoteCount({ isVisible, count }: AuthorNoteCountProps) {
    if (!isVisible) return null
    return (
        <Text>
            Notes: <Text testID="author-note-count">{count}</Text>
        </Text>
    )
}

interface FieldErrorProps {
    message: string
    testID: string
}

// The server's message for one field of the form, under its input.
function FieldError({ message, testID }: FieldErrorProps) {
    if (message === '') return null
    return (
        <Text style={styles.error} role="alert" testID={testID}>
            {message}
        </Text>
    )
}

interface DeleteNameButtonProps {
    isVisible: boolean
    onPress: () => void
}

function DeleteNameButton({ isVisible, onPress }: DeleteNameButtonProps) {
    if (!isVisible) return null
    return (
        <Pressable style={styles.button} onPress={onPress} testID="author-delete">
            <Text>Delete name</Text>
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
    const { notes, isReady, isAdmin, author, title, setTitle, isPrivate, setIsPrivate, error, hasError, titleError, addNote, deleteNote, togglePrivate, toggleSigned } =
        useNotes()
    const firstFive = useFirstFive()
    const syncProblem = useSyncProblem()
    const publicCount = usePublicCount()
    const countProblem = useCountProblem()
    const rows = notes.map((note) => (
        <NoteRow
            key={note.id}
            note={note}
            isAdmin={isAdmin}
            hasAuthor={author.hasAuthor}
            onDelete={deleteNote}
            onTogglePrivate={togglePrivate}
            onToggleSigned={toggleSigned}
        />
    ))

    return (
        <View style={styles.screen}>
            <Text style={styles.heading}>Notes</Text>
            <AuthorForm
                isVisible={author.isReady}
                hasAuthor={author.hasAuthor}
                noteCount={author.noteCount}
                name={author.name}
                onChangeName={author.setName}
                onSave={author.saveName}
                onDelete={author.deleteName}
            />
            <View style={styles.form}>
                <TextInput
                    style={styles.input}
                    value={title}
                    onChangeText={setTitle}
                    placeholder="Title"
                    aria-label="Title"
                    aria-invalid={titleError !== ''}
                    testID="note-title-input"
                />
                <Text>Private</Text>
                <Switch value={isPrivate} onValueChange={setIsPrivate} testID="note-private-switch" />
                <Pressable style={styles.button} onPress={addNote} testID="note-add">
                    <Text>Add</Text>
                </Pressable>
            </View>
            <FieldError message={titleError} testID="note-title-error" />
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
