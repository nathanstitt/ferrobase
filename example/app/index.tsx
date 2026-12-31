import { newId, type RefusedWrite } from '@ferrobase/client'
import { eq, useLiveQuery } from '@tanstack/react-db'
import { useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'
import { Pressable, StyleSheet, Switch, Text, TextInput, View } from 'react-native'
import { latestOnly } from '../lib/latest-load'
import { createSettle, type Outcome, type Settleable } from '../lib/settle'
import { auth } from '../lib/auth'
import { type Note, useDb } from '../lib/db'

/** The message of a failure, for the page. */
function messageOf(cause: unknown): string {
    return cause instanceof Error ? cause.message : String(cause)
}

// The offline write queue: its status (the count of unsent writes, the mode), and the writes that the server refused,
// which stay in the list until the user dismisses each one. With the queue, a refusal of the server never comes through
// the transaction of a write (it settles when the write is stored): it comes through `onRefused` and `refused()`.
function useQueue() {
    const { writeQueue } = useDb()
    const status = useSyncExternalStore(writeQueue.subscribe, writeQueue.status)
    const [refused, setRefused] = useState<RefusedWrite[]>([])
    const [problem, setProblem] = useState('')

    // Loads of the list can end out of order (after a refusal and after a dismiss): only the newest one shows, else a
    // dismissed row could come back for a moment. A load that succeeds ends the problem of an earlier one.
    const loadRefused = useMemo(() => {
        const run = latestOnly<RefusedWrite[]>(
            (list) => {
                setRefused(list)
                setProblem('')
            },
            (cause) => setProblem(messageOf(cause))
        )
        return () => run(() => writeQueue.refused())
    }, [writeQueue])
    useEffect(() => {
        void loadRefused()
        return writeQueue.onRefused(() => void loadRefused())
    }, [writeQueue, loadRefused])

    const dismiss = (key: string) =>
        writeQueue.dismiss(key).then(
            () => loadRefused(),
            (cause: unknown) => setProblem(messageOf(cause))
        )
    // Signing out deletes the stored queue of the user (the unsent writes too; the connection does it through
    // `auth.onSignOut`), ends the session on the server, and closes the connection. The layout then shows the sign-in page.
    const signOut = () => void auth.signOut()
    // The same for this session and each other one of the user.
    const signOutAll = () => void auth.signOutAll()

    return { status, refused, problem, dismiss, signOut, signOutAll }
}

interface RefusedRowProps {
    write: RefusedWrite
    onDismiss: (key: string) => void
}

// A write that the server refused: its code and message, until the user dismisses it.
function RefusedRow({ write, onDismiss }: RefusedRowProps) {
    return (
        <View style={styles.row} testID={`refused-row-${write.key}`}>
            <Text style={styles.error} testID={`refused-code-${write.key}`}>
                {write.code}
            </Text>
            <Text style={styles.rowTitle} testID={`refused-message-${write.key}`}>
                {write.message}
            </Text>
            <Pressable style={styles.button} onPress={() => onDismiss(write.key)} testID={`refused-dismiss-${write.key}`}>
                <Text>Dismiss</Text>
            </Pressable>
        </View>
    )
}

/**
 * The message of the newest write of `refused` whose field at fault is `field` and that the device made at `since` or
 * later: with the queue, the server's refusal of a form's write comes through the refused list, and a newer write of
 * the form (`since`) clears it from the field. Empty when there is none.
 */
function fieldErrorOf(refused: RefusedWrite[], field: string, since: number): string {
    let newest: RefusedWrite | undefined
    for (const write of refused) {
        if (write.field === field && write.createdAt >= since && (newest === undefined || write.createdAt >= newest.createdAt)) newest = write
    }
    return newest?.message ?? ''
}

// The user's own `users` row holds the role. Until it has loaded, the user is not an admin, so no extra delete buttons show.
function useCurrentUser() {
    const { usersCollection, userId } = useDb()
    const { data: users } = useLiveQuery((query) => query.from({ user: usersCollection }).where(({ user }) => eq(user.id, userId)))
    const isAdmin = users[0]?.role === 'admin'
    return { isAdmin }
}

/** A note of the list, with the name of its author (undefined when the note has no author, or its author has no row). */
type ListedNote = Note & { authorName: string | undefined }

// The user's own author row (its id is the user id). The name form shows only after this query has loaded, so that a
// save never inserts a second row for a user who has one.
function useAuthor(settle: (transaction: Settleable) => Promise<void>) {
    const { authorsCollection, userId } = useDb()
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
    const { notesCollection, authorsCollection, userId } = useDb()
    const { isAdmin } = useCurrentUser()
    const [outcome, setOutcome] = useState<Outcome>({ message: '' })
    // A rejection that names the title shows under the title input; each other one shows on the error line.
    const localTitleError = outcome.field === 'title' ? outcome.message : ''
    const error = outcome.field === 'title' ? '' : outcome.message
    const hasError = error !== ''
    // When the user last added a note (the device's clock): a refusal of the server of an older add leaves the field.
    const [lastAdd, setLastAdd] = useState(0)

    // With the offline queue, a write's transaction settles when the write is stored on the device. It rejects only when
    // the queue does not take the write (a full queue, a storage error, a write the client refuses), and then the change
    // reverts; that rejection is the message to show. A refusal of the server is in the refused list (`useQueue`); one
    // that names the title shows under the title input too. A late success of an older write does not clear a newer
    // rejection (see `createSettle`).
    // `saving`: the changes on the screen whose store step has not ended (a reload now would lose them).
    const [saving, setSaving] = useState(0)
    const settle = useMemo(() => createSettle(setOutcome, (delta) => setSaving((count) => count + delta)), [])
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
        setLastAdd(Date.now())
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
    // Rename a note to the text of the title input.
    const renameNote = async (note: Note) => {
        const transaction = notesCollection.update(note.id, (draft) => {
            draft.title = title
        })
        setTitle('')
        await settle(transaction)
    }

    return {
        notes,
        isReady,
        isAdmin,
        author,
        title,
        setTitle,
        isPrivate,
        setIsPrivate,
        error,
        hasError,
        localTitleError,
        lastAdd,
        saving,
        addNote,
        deleteNote,
        togglePrivate,
        toggleSigned,
        renameNote,
    }
}

// The search box: each change of the text asks the live search for the new text. A refused text (for example one longer
// than 256 bytes, or a word in too many notes) shows on the search's error line; the list keeps the rows of the last
// text. Only the answer of the newest text sets the line, so the next good text clears it.
function useSearch() {
    const { notesSearchCollection } = useDb()
    const [text, setText] = useState('')
    const [refusal, setRefusal] = useState('')
    const newest = useRef(0)
    const { data: hits } = useLiveQuery((query) => query.from({ hit: notesSearchCollection }))

    function changeSearch(next: string) {
        setText(next)
        newest.current += 1
        const call = newest.current
        // `then` turns a throw of `utils.search` (a text that the server would refuse) into a rejection too.
        Promise.resolve(next)
            .then((asked) => notesSearchCollection.utils.search(asked))
            .then(
                () => {
                    if (call === newest.current) setRefusal('')
                },
                (refused: unknown) => {
                    if (call === newest.current) setRefusal(messageOf(refused))
                }
            )
    }

    return { text, hits, refusal, changeSearch }
}

interface SearchRefusalProps {
    message: string
}

function SearchRefusal({ message }: SearchRefusalProps) {
    if (message === '') return null
    return (
        <Text style={styles.error} testID="search-error">
            {message}
        </Text>
    )
}

interface SearchResultsProps {
    hits: Pick<Note, 'id' | 'title'>[]
}

function SearchResults({ hits }: SearchResultsProps) {
    const rows = hits.map((hit) => (
        <Text key={hit.id} testID="search-hit">
            {hit.title}
        </Text>
    ))
    return <View testID="search-results">{rows}</View>
}

// The first five notes by title: an ordered and limited live query, which the server serves as a window.
function useFirstFive() {
    const { notesCollection } = useDb()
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
    onRename: (note: Note) => void
}

// The buttons follow the rules of the notes schema: the owner changes a note; the owner or an admin deletes it.
function NoteRow({ note, isAdmin, hasAuthor, onDelete, onTogglePrivate, onToggleSigned, onRename }: NoteRowProps) {
    const { userId } = useDb()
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
                <RenameButton isVisible={isMine} id={note.id} onPress={() => onRename(note)} />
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

interface RenameButtonProps {
    isVisible: boolean
    id: string
    onPress: () => void
}

// Gives the note the text of the title input as its title.
function RenameButton({ isVisible, id, onPress }: RenameButtonProps) {
    if (!isVisible) return null
    return (
        <Pressable style={styles.button} onPress={onPress} testID={`note-rename-${id}`}>
            <Text>Rename</Text>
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
    const { notesCollection } = useDb()
    return useSyncExternalStore(
        (changed) => notesCollection.on('health:change', changed),
        () => {
            const cause = notesCollection.health.failureReason?.cause
            if (cause === undefined) return ''
            return cause instanceof Error ? cause.message : String(cause)
        }
    )
}

// The same for the live search: a search that passes its budget later (`too_many_rows` with the limit `search`) ends,
// its rows stay, and the line clears when the rows of another text come (or the box is empty).
function useSearchProblem(): string {
    const { notesSearchCollection } = useDb()
    return useSyncExternalStore(
        (changed) => notesSearchCollection.on('health:change', changed),
        () => {
            const cause = notesSearchCollection.health.failureReason?.cause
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
    const { publicCountCollection } = useDb()
    const { data, isReady } = useLiveQuery((query) => query.from({ count: publicCountCollection }))
    return { isReady, total: data[0]?.total ?? 0 }
}

// A problem of the count: a refusal of its first answer (status `error`, the error in `health.error`), or an error that
// ended it after its first answer (`health.failureReason`; the last count stays). Without it a count in error would
// show nothing for ever.
function useCountProblem(): string {
    const { publicCountCollection } = useDb()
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
    const {
        notes,
        isReady,
        isAdmin,
        author,
        title,
        setTitle,
        isPrivate,
        setIsPrivate,
        error,
        hasError,
        localTitleError,
        lastAdd,
        saving,
        addNote,
        deleteNote,
        togglePrivate,
        toggleSigned,
        renameNote,
    } = useNotes()
    const search = useSearch()
    const firstFive = useFirstFive()
    const syncProblem = useSyncProblem()
    const publicCount = usePublicCount()
    const countProblem = useCountProblem()
    const searchProblem = useSearchProblem()
    const queue = useQueue()
    // The server's refusal of the newest add that names the title (server code's `reject(..., { field: 'title' })`), or a
    // rejection of the queue that names it.
    const titleError = localTitleError || fieldErrorOf(queue.refused, 'title', lastAdd)
    const refusedRows = queue.refused.map((write) => <RefusedRow key={write.key} write={write} onDismiss={queue.dismiss} />)
    const rows = notes.map((note) => (
        <NoteRow
            key={note.id}
            note={note}
            isAdmin={isAdmin}
            hasAuthor={author.hasAuthor}
            onDelete={deleteNote}
            onTogglePrivate={togglePrivate}
            onToggleSigned={toggleSigned}
            onRename={renameNote}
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
            <TextInput style={styles.input} value={search.text} onChangeText={search.changeSearch} placeholder="Search titles" testID="search-box" />
            <SearchResults hits={search.hits} />
            <SearchRefusal message={search.refusal} />
            <ErrorLine isVisible={hasError} message={error} />
            <SyncProblem message={syncProblem} />
            <SyncProblem message={countProblem} />
            <SyncProblem message={searchProblem} />
            <SyncProblem message={queue.problem} />
            <View style={styles.form}>
                <Text>Unsent changes:</Text>
                <Text testID="queue-entries">{queue.status.entries}</Text>
                <Text testID="queue-mode">{queue.status.mode}</Text>
                <Text>Saving:</Text>
                <Text testID="queue-saving">{saving}</Text>
                <Pressable style={styles.button} onPress={queue.signOut} testID="sign-out">
                    <Text>Sign out</Text>
                </Pressable>
                <Pressable style={styles.button} onPress={queue.signOutAll} testID="sign-out-all">
                    <Text>Sign out everywhere</Text>
                </Pressable>
            </View>
            {refusedRows}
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
