// `fs` for QuickJS. Reads go to Rust; writes stay in memory and later reads see them, so uniwind's
// artifact (`uniwind.css`) reaches Tailwind without a write to node_modules.
import { resolve } from 'path'

const written = new Map()
const read = (p) => {
    const file = resolve(String(p))
    if (written.has(file)) return written.get(file)
    return __readFile(file)
}
export const readFileSync = (p) => {
    const content = read(p)
    if (content === null) throw Object.assign(new Error(`ENOENT: ${p}`), { code: 'ENOENT' })
    return content
}
export const existsSync = (p) => read(p) !== null
export const writeFileSync = (p, content) => void written.set(resolve(String(p)), String(content))
export const renameSync = (from, to) => {
    written.set(resolve(String(to)), readFileSync(from))
    written.delete(resolve(String(from)))
}
export const rmSync = (p) => void written.delete(resolve(String(p)))
export const mkdirSync = () => {}
export const promises = { readFile: async (p) => readFileSync(p), stat: async () => ({ mtimeMs: 0 }) }
export default { readFileSync, existsSync, writeFileSync, renameSync, rmSync, mkdirSync, promises }
