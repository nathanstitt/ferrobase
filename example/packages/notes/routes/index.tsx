import { Redirect } from 'one'

// The mount `/notes` (the target of the package's nav entry) opens the about page of the package.
export default function NotesIndex() {
    return <Redirect href="/notes/about" />
}
