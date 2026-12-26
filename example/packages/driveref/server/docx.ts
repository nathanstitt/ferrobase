// The map between the paragraphs of a document and the docx model of `convert` (spec 2d section 16.2). The model keeps
// what a paragraph does not show: with a source file, each part that stays equal keeps its bytes.
import { convert } from 'ferrobase:server'

interface Run {
    props: unknown
    content: { type: string; value: unknown }
}
interface Paragraph {
    props: unknown
    content: { type: string; value: Run }[]
    kept?: unknown
}
type Block = { type: 'paragraph'; value: Paragraph } | { type: 'table' | 'unknown'; value: unknown }
interface Model {
    body: Block[]
}

// The one place that trusts the form of the model: `convert.read` and `convert.write` check it.
async function modelOf(bytes: Uint8Array): Promise<Model> {
    return (await convert.read(bytes, { format: 'docx' })).model as Model
}

const runText = (paragraph: Paragraph): string =>
    paragraph.content.map((child) => (child.type === 'run' && child.value.content.type === 'text' ? String(child.value.content.value) : '')).join('')

/** The text of each paragraph of a docx file; `null` for a file with another block, such as a table. */
export async function paragraphsOfFile(bytes: Uint8Array): Promise<string[] | null> {
    const { body } = await modelOf(bytes)
    const paragraphs = body.flatMap((block) => (block.type === 'paragraph' ? [runText(block.value)] : []))
    return paragraphs.length === body.length ? paragraphs : null
}

/** A docx file with the paragraphs `texts`, written into `source` when there is one. */
export async function fileOf(texts: readonly string[], source: Uint8Array | undefined): Promise<Uint8Array> {
    // With no source, a file of one paragraph gives the parts that a model needs.
    const blank = source ?? (await convert.file(new TextEncoder().encode('blank'), { from: 'md', to: 'docx' })).bytes
    const model = await modelOf(blank)
    const held = model.body.flatMap((block) => (block.type === 'paragraph' ? [block.value] : []))
    model.body = texts.map((text, index) => {
        const base = held[index] ?? held[0]
        if (base !== undefined && runText(base) === text) return { type: 'paragraph', value: base }
        const props = base?.content.find((child) => child.type === 'run')?.value.props
        const run = { type: 'run', value: { props, content: { type: 'text', value: text } } }
        return { type: 'paragraph', value: { props: base?.props, content: [run] } }
    })
    return (await convert.write(model, { format: 'docx', source })).bytes
}
