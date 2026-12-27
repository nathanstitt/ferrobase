// The Yjs layout of a document: the XML fragment `prosemirror` holds `paragraph` elements, each with one text.
import * as Y from 'yjs'

const ROOT = 'prosemirror'

function documentOf(state: Uint8Array): Y.Doc {
    const doc = new Y.Doc()
    Y.applyUpdate(doc, state)
    return doc
}

function textOf(node: unknown): string {
    if (node instanceof Y.XmlElement) return node.toArray().map(textOf).join('')
    if (node instanceof Y.XmlText) return node.toDelta().map((part: { insert: unknown }) => String(part.insert)).join('')
    return ''
}

/** The text of each paragraph of the state. */
export function paragraphsOf(state: Uint8Array): string[] {
    return documentOf(state).getXmlFragment(ROOT).toArray().map(textOf)
}

function paragraph(text: string): Y.XmlElement {
    const element = new Y.XmlElement('paragraph')
    element.insert(0, [new Y.XmlText(text)])
    return element
}

/** The update that makes the paragraphs of the state equal to `next`: it keeps the equal ones at the start and at the end. */
export function updateTo(state: Uint8Array, next: readonly string[]): Uint8Array {
    const doc = documentOf(state)
    const before = Y.encodeStateVector(doc)
    const fragment = doc.getXmlFragment(ROOT)
    const now = fragment.toArray().map(textOf)
    const shorter = Math.min(now.length, next.length)
    let start = 0
    while (start < shorter && now[start] === next[start]) start++
    let end = 0
    while (end < shorter - start && now[now.length - 1 - end] === next[next.length - 1 - end]) end++
    doc.transact(() => {
        fragment.delete(start, now.length - start - end)
        fragment.insert(start, next.slice(start, next.length - end).map(paragraph))
    })
    return Y.encodeStateAsUpdate(doc, before)
}
