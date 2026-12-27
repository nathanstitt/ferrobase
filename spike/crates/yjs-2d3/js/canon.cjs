// The canonical reads of a root that the fixtures and the checks compare (the Rust side writes the same form,
// spike/crates/yjs-2d3/src/canon.rs).
//   xml:  an array of nodes; an element is {tag, attrs, children}, a text is {text: [{insert, attrs}]}
//         (an embed is {embed, attrs}).
//   map:  Y.Map.toJSON().
//   text: Y.Text.toString().
// `canonical` writes JSON with sorted keys and numbers as JavaScript writes them.
'use strict'

function xmlTree(Y, node) {
    return node.toArray().map((child) => {
        if (child instanceof Y.XmlText) {
            return {
                text: child.toDelta().map((op) => {
                    const attrs = op.attributes || {}
                    return typeof op.insert === 'string' ? { insert: op.insert, attrs } : { embed: op.insert, attrs }
                }),
            }
        }
        if (child instanceof Y.XmlElement) {
            return { tag: child.nodeName, attrs: child.getAttributes(), children: xmlTree(Y, child) }
        }
        throw new Error('an XML child that is not an element or a text')
    })
}

function read(Y, doc, name, kind) {
    if (kind === 'xml') return xmlTree(Y, doc.getXmlFragment(name))
    if (kind === 'map') return doc.getMap(name).toJSON()
    if (kind === 'text') return doc.getText(name).toString()
    throw new Error(`unknown kind ${kind}`)
}

function canonical(value) {
    if (Array.isArray(value)) return `[${value.map(canonical).join(',')}]`
    if (value && typeof value === 'object') {
        return `{${Object.keys(value)
            .sort()
            .map((k) => `${JSON.stringify(k)}:${canonical(value[k])}`)
            .join(',')}}`
    }
    return JSON.stringify(value)
}

module.exports = { read, canonical }
