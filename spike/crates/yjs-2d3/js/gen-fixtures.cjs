// Spike 2d-3 S7 (task 1b): makes the fixed client-update fixtures of the shapes that tinycld uses, with the
// JavaScript `yjs` and the ProseMirror binding (`@tiptap/y-tiptap`) of a tinycld checkout. All text is made up.
//
//   node gen-fixtures.cjs <node_modules dir of tinycld> <output dir>
//
// Run it from a scratch dir outside both repos. It reads the packages by absolute path and writes only into
// <output dir>. For each fixture <name> it writes:
//   <name>.updates   each update of a local transaction, in order: a u32 little-endian length, then the bytes;
//   <name>.state     Y.encodeStateAsUpdate of the final document (V1);
//   <name>.expect.json  what JavaScript reads: each root (kind, canonical value of canon.cjs, and for an XML
//                       fragment its toString()) and the state vector.
// Also `text.v2.state` (Y.encodeStateAsUpdateV2 of the text document): an engine must refuse it, not misread it.
'use strict'
const fs = require('node:fs')
const path = require('node:path')

const [modules, out] = process.argv.slice(2)
if (!modules || !out) {
    throw new Error('usage: gen-fixtures.cjs <node_modules dir> <output dir>')
}
const Y = require(path.join(modules, 'yjs'))
const { Schema, Node } = require(path.join(modules, 'prosemirror-model'))
const { prosemirrorToYXmlFragment, updateYFragment } = require(path.join(modules, '@tiptap/y-tiptap'))
const awarenessProtocol = require(path.join(modules, 'y-protocols/dist/awareness.cjs'))
const { read } = require('./canon.cjs')

// A small schema of the node and mark kinds that the tinycld editors use (tiptap StarterKit names).
const schema = new Schema({
    nodes: {
        doc: { content: 'block+' },
        paragraph: { group: 'block', content: 'inline*', attrs: { textAlign: { default: null } } },
        heading: { group: 'block', content: 'inline*', attrs: { level: { default: 1 }, textAlign: { default: null } } },
        bulletList: { group: 'block', content: 'listItem+' },
        listItem: { content: 'paragraph+' },
        text: { group: 'inline' },
        hardBreak: { group: 'inline', inline: true },
    },
    marks: {
        bold: {},
        italic: {},
        link: { attrs: { href: {}, target: { default: null } } },
        textStyle: { attrs: { fontSize: { default: null } } },
    },
})

const text = (value, marks) => (marks ? { type: 'text', text: value, marks } : { type: 'text', text: value })

// A document with a client id, that records the update of each local transaction.
function peer(clientID) {
    const doc = new Y.Doc()
    doc.clientID = clientID
    const updates = []
    doc.on('update', (update, origin) => {
        if (origin !== 'remote') {
            updates.push(update)
        }
    })
    return { doc, updates }
}

function syncInto(from, to) {
    Y.applyUpdate(to.doc, Y.encodeStateAsUpdate(from.doc, Y.encodeStateVector(to.doc)), 'remote')
}

function setFragment(p, name, json) {
    const fragment = p.doc.getXmlFragment(name)
    const node = Node.fromJSON(schema, json)
    p.doc.transact(() => {
        if (fragment.length === 0) {
            prosemirrorToYXmlFragment(node, fragment)
        } else {
            updateYFragment(p.doc, fragment, node, { mapping: new Map(), isOMark: new Map() })
        }
    })
}

function frame(updates) {
    const parts = []
    for (const update of updates) {
        const length = Buffer.alloc(4)
        length.writeUInt32LE(update.length, 0)
        parts.push(length, Buffer.from(update))
    }
    return Buffer.concat(parts)
}

function expectOf(doc, roots) {
    const reads = {}
    for (const [name, kind] of Object.entries(roots)) {
        reads[name] = { kind, value: read(Y, doc, name, kind) }
        if (kind === 'xml') {
            reads[name].string = doc.getXmlFragment(name).toString()
        }
    }
    const stateVector = [...Y.decodeStateVector(Y.encodeStateVector(doc)).entries()].sort((a, b) => a[0] - b[0])
    return { roots: reads, stateVector }
}

function write(name, peers, final, roots) {
    const updates = peers.flatMap((p) => p.updates)
    fs.writeFileSync(path.join(out, `${name}.updates`), frame(updates))
    fs.writeFileSync(path.join(out, `${name}.state`), Buffer.from(Y.encodeStateAsUpdate(final.doc)))
    const expect = expectOf(final.doc, roots)
    expect.updates = updates.length
    fs.writeFileSync(path.join(out, `${name}.expect.json`), `${JSON.stringify(expect, null, 2)}\n`)
}

// Text: the `prosemirror` fragment with marks and node attributes, edited by a second client through the binding,
// and the side maps of the text package (`clientAuthors`, `suggestions`).
function textFixture() {
    const a = peer(11)
    const b = peer(12)
    setFragment(a, 'prosemirror', {
        type: 'doc',
        content: [
            { type: 'heading', attrs: { level: 1, textAlign: null }, content: [text('Quarterly plan')] },
            {
                type: 'paragraph',
                attrs: { textAlign: 'left' },
                content: [
                    text('Ship the '),
                    text('first', [{ type: 'bold' }]),
                    text(' draft and '),
                    text('review', [{ type: 'italic' }, { type: 'bold' }]),
                    text(' it.'),
                ],
            },
            {
                type: 'bulletList',
                content: [
                    { type: 'listItem', content: [{ type: 'paragraph', content: [text('one')] }] },
                    { type: 'listItem', content: [{ type: 'paragraph', content: [text('two'), { type: 'hardBreak' }, text('lines')] }] },
                ],
            },
        ],
    })
    a.doc.transact(() => {
        a.doc.getMap('clientAuthors').set('11', 'user-a')
    })
    syncInto(a, b)
    setFragment(b, 'prosemirror', {
        type: 'doc',
        content: [
            { type: 'heading', attrs: { level: 2, textAlign: 'center' }, content: [text('Quarterly plan ✓ 😀')] },
            {
                type: 'paragraph',
                attrs: { textAlign: 'left' },
                content: [
                    text('Ship the '),
                    text('first', [{ type: 'bold' }]),
                    text(' draft, see '),
                    text('the notes', [{ type: 'link', attrs: { href: 'https://example.com/notes', target: '_blank' } }]),
                    text(' and '),
                    text('size', [{ type: 'textStyle', attrs: { fontSize: 12.5 } }]),
                    text('.'),
                ],
            },
            {
                type: 'bulletList',
                content: [{ type: 'listItem', content: [{ type: 'paragraph', content: [text('two'), { type: 'hardBreak' }, text('lines')] }] }],
            },
        ],
    })
    b.doc.transact(() => {
        b.doc.getMap('clientAuthors').set('12', 'user-b')
        const suggestion = new Y.Map()
        b.doc.getMap('suggestions').set('s1', suggestion)
        suggestion.set('kind', 'insert')
        suggestion.set('author', 'user-b')
        suggestion.set('createdAt', 1797400000000)
        suggestion.set('resolved', false)
        suggestion.set('weight', 0.25)
        suggestion.set('note', null)
    })
    syncInto(b, a)
    write('text', [a, b], a, { prosemirror: 'xml', clientAuthors: 'map', suggestions: 'map' })
    fs.writeFileSync(path.join(out, 'text.v2.state'), Buffer.from(Y.encodeStateAsUpdateV2(a.doc)))
}

// Calc: the `sheets` and `cells` maps of a workbook (nested maps and an array), as calc's bootstrap and its
// clients write them, with numbers (integers, floats, a large integer), booleans and null.
function calcFixture() {
    const a = peer(21)
    const b = peer(22)
    a.doc.transact(() => {
        const sheets = a.doc.getMap('sheets')
        const meta = new Y.Map()
        sheets.set('sheet1', meta)
        meta.set('name', 'Budget')
        meta.set('position', 0)
        meta.set('rowCount', 1000)
        meta.set('colCount', 26)
        meta.set('frozenRows', 1)
        const merges = new Y.Map()
        meta.set('merges', merges)
        const merge = new Y.Map()
        merges.set('0:0', merge)
        merge.set('rowSpan', 1)
        merge.set('colSpan', 3)
        const formats = new Y.Array()
        meta.set('conditionalFormats', formats)
        const rule = new Y.Map()
        formats.push([rule])
        rule.set('range', 'B2:B20')
        rule.set('kind', 'greaterThan')
        rule.set('values', [100, 2.5])
        const cells = a.doc.getMap('cells')
        const cell = (key, kind, raw, display, extra) => {
            const map = new Y.Map()
            cells.set(key, map)
            map.set('kind', kind)
            map.set('raw', raw)
            map.set('display', display)
            for (const [k, v] of Object.entries(extra || {})) {
                map.set(k, v)
            }
            return map
        }
        cell('sheet1:0:0', 'string', 'Item', 'Item')
        cell('sheet1:1:0', 'string', 'Coffee', 'Coffee')
        cell('sheet1:1:1', 'number', 12, '12')
        cell('sheet1:2:1', 'number', 1.5, '1.5')
        cell('sheet1:3:1', 'number', 4294967297, '4294967297')
        const total = cell('sheet1:4:1', 'number', 4294967310.5, '4294967310.5', { formula: '=SUM(B2:B4)' })
        const style = new Y.Map()
        total.set('style', style)
        const font = new Y.Map()
        style.set('font', font)
        font.set('bold', true)
        font.set('size', 11)
        style.set('numberFormat', '0.00')
        cell('sheet1:5:1', 'boolean', true, 'TRUE')
        a.doc.getMap('workbook').set('locale', 'en-US')
        a.doc.getMap('namedRanges').set('Total', 'sheet1!B5')
    })
    syncInto(a, b)
    b.doc.transact(() => {
        const cells = b.doc.getMap('cells')
        cells.get('sheet1:1:1').set('raw', -7)
        cells.get('sheet1:1:1').set('display', '-7')
        cells.delete('sheet1:5:1')
        const map = new Y.Map()
        cells.set('sheet1:6:0', map)
        map.set('kind', 'string')
        map.set('raw', 'Tea ☕')
        map.set('display', 'Tea ☕')
        map.set('note', null)
    })
    syncInto(b, a)
    write('calc', [a, b], a, { sheets: 'map', cells: 'map', workbook: 'map', namedRanges: 'map' })
}

// Boards: one document for a board, one fragment for each card's description (`card:<id>`) and for a custom
// collaborative field (`card:<id>:md:<key>`), as boards/server/bootstrap.go names them. Also an awareness update of
// y-protocols (the presence of the board room).
function boardsFixture() {
    const a = peer(31)
    const b = peer(32)
    setFragment(a, 'card:c1', {
        type: 'doc',
        content: [{ type: 'paragraph', content: [text('Fix the '), text('login', [{ type: 'bold' }]), text(' page')] }],
    })
    setFragment(a, 'card:c1:md:notes', { type: 'doc', content: [{ type: 'paragraph', content: [text('Notes here')] }] })
    syncInto(a, b)
    setFragment(b, 'card:c2', { type: 'doc', content: [{ type: 'heading', attrs: { level: 3 }, content: [text('Second card')] }] })
    setFragment(b, 'card:c1', {
        type: 'doc',
        content: [{ type: 'paragraph', content: [text('Fix the '), text('login', [{ type: 'bold' }, { type: 'italic' }]), text(' page today')] }],
    })
    syncInto(b, a)
    write('boards', [a, b], a, { 'card:c1': 'xml', 'card:c1:md:notes': 'xml', 'card:c2': 'xml' })

    const awareness = new awarenessProtocol.Awareness(a.doc)
    awareness.setLocalState({ user: { name: 'Ann', color: 'teal' }, cursor: null, card: 'c1' })
    const join = awarenessProtocol.encodeAwarenessUpdate(awareness, [a.doc.clientID])
    awareness.setLocalState(null)
    const leave = awarenessProtocol.encodeAwarenessUpdate(awareness, [a.doc.clientID])
    awareness.destroy()
    fs.writeFileSync(path.join(out, 'boards.awareness'), frame([join, leave]))
}

fs.mkdirSync(out, { recursive: true })
textFixture()
calcFixture()
boardsFixture()
process.stdout.write(`yjs ${require(path.join(modules, 'yjs/package.json')).version} fixtures written\n`)
