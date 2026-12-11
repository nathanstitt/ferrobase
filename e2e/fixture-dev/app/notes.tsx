import { newId } from '@ferrobase/client'
import { useLiveQuery } from '@tanstack/react-db'
import { useState } from 'react'
import { notesCollection, userId } from '../lib/db'

// A live list of the notes and a form that adds one: the smallest form of the example's notes page.
function useNotes() {
    const { data: notes, isReady } = useLiveQuery((query) => query.from({ note: notesCollection }).orderBy(({ note }) => note.title))
    const [title, setTitle] = useState('')
    const addNote = () => {
        notesCollection.insert({ id: newId(), title, private: false, owner: userId, author: null })
        setTitle('')
    }
    return { notes, isReady, title, setTitle, addNote }
}

export default function Notes() {
    const { notes, isReady, title, setTitle, addNote } = useNotes()
    const rows = notes.map((note) => (
        <li key={note.id} data-testid="note">
            {note.title}
        </li>
    ))
    return (
        <div>
            <input data-testid="note-title" value={title} onChange={(event) => setTitle(event.target.value)} />
            <button type="button" data-testid="note-add" onClick={addNote}>
                Add
            </button>
            <span data-testid="notes-ready">{isReady ? 'ready' : 'loading'}</span>
            <ul>{rows}</ul>
        </div>
    )
}
