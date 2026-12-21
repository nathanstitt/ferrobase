import type { APIRoute } from 'astro'
import { getCollection } from 'astro:content'

export async function getStaticPaths() {
    const docs = await getCollection('docs')
    return docs.map(entry => ({ params: { slug: entry.id }, props: { text: `# ${entry.data.title}\n\n${entry.body}\n` } }))
}

export const GET: APIRoute = ({ props }) =>
    new Response(props.text, { headers: { 'Content-Type': 'text/markdown; charset=utf-8' } })
