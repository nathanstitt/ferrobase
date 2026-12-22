// Writes wire-kinds.bin: Update V1 frames from JavaScript Yjs 13.6.33 that hold each struct kind, content kind, type
// ref, Any tag and item form that the wire grammar of scan_update accepts (L10, tests/doc_logic.rs).
//
// The file is a list of frames: each a u32 little-endian length, then the bytes of one update.
//
// Run it once with node, next to a node_modules folder that holds yjs 13.6.33 and its lib0 (an ES module resolves a
// bare import from the folder of the script, so copy this script into that folder first):
//   node wire-kinds.mjs <path of wire-kinds.bin>
import { writeFileSync } from 'node:fs'
import * as Y from 'yjs'

if (Y.Doc === undefined) throw new Error('no yjs')
const out = process.argv[2]
if (!out) throw new Error('usage: node wire-kinds.mjs <path of wire-kinds.bin>')

const frames = []

// Frame 1: one document with each content kind, each type ref, each Any tag and each item form.
const doc = new Y.Doc({ gc: true })
doc.clientID = 7

// A root text: a string with a surrogate pair (clock length 3), a format, an embed, and an insert at the start (an
// item with a right origin only). A deleted run gives ContentDeleted.
const text = doc.getText('text')
doc.transact(() => text.insert(0, 'a😀b'))
doc.transact(() => text.format(0, 1, { bold: true }))
doc.transact(() => text.insertEmbed(3, { image: 'x' }))
doc.transact(() => text.insert(0, 'R'))
doc.transact(() => text.insert(5, 'zz'))
doc.transact(() => text.delete(5, 2))

// A root map: a key with no origin (a parentSub), the same key set twice (an origin and bit 0x20, no parentSub
// string), a binary, each type ref, and a subdocument.
const map = doc.getMap('map')
doc.transact(() => map.set('k', 1))
doc.transact(() => map.set('k', 2))
doc.transact(() => map.set('bin', new Uint8Array([1, 2, 3])))
doc.transact(() => {
    map.set('array', new Y.Array())
    map.set('map', new Y.Map())
    map.set('text', new Y.Text('x'))
    map.set('element', new Y.XmlElement('p'))
    map.set('fragment', new Y.XmlFragment())
    map.set('xmltext', new Y.XmlText('y'))
    map.set('sub', new Y.Doc({ guid: 'sub-1' }))
})
// The first item of a nested type has its parent as an item id.
doc.transact(() => map.get('array').insert(0, [1]))
// The children of a deleted type become GC structs.
doc.transact(() => map.get('map').set('child', 'c'))
doc.transact(() => map.set('gone', new Y.Map()))
doc.transact(() => map.get('gone').set('x', 1))
doc.transact(() => map.delete('gone'))

// A root array with each Any tag: an integer, a float32, a float64, false, true, a string, an array, and an object
// that holds undefined, null, a bigint and a buffer (Yjs takes these four only inside an object or an array).
const any = doc.getArray('any')
const inner = { u: undefined, n: null, big: 2n ** 40n, buf: new Uint8Array([9]), a: { b: [1] } }
doc.transact(() => any.insert(0, [5, 1.5, 0.1, false, true, 's', inner, [1, [2]]]))
frames.push(Y.encodeStateAsUpdate(doc))

// Frame 2: a merged update with a gap, which holds a Skip.
const gap = new Y.Doc()
gap.clientID = 8
const parts = []
gap.on('update', (update) => parts.push(update))
const gapText = gap.getText('gap')
gap.transact(() => gapText.insert(0, 'ab'))
gap.transact(() => gapText.insert(2, 'cd'))
gap.transact(() => gapText.insert(4, 'ef'))
if (parts.length !== 3) throw new Error(`expected 3 updates, got ${parts.length}`)
frames.push(Y.mergeUpdates([parts[0], parts[2]]))

const size = frames.reduce((total, frame) => total + 4 + frame.length, 0)
const bytes = new Uint8Array(size)
const view = new DataView(bytes.buffer)
let at = 0
for (const frame of frames) {
    view.setUint32(at, frame.length, true)
    bytes.set(frame, at + 4)
    at += 4 + frame.length
}
writeFileSync(out, bytes)
