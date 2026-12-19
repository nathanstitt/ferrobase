// The next frame is a line, a count of bytes or the lines up to a text: no other form exists.
import { listeners } from 'ferrobase:server'

listeners.define('notes.words', {
    port: 7000,
    onFrame: () => ({ next: 'word' }), // error here
})
