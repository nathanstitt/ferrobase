// `fs` for QuickJS. Every read goes to Rust (`__readFile`), which serves files written in this run
// first and grants other reads only inside the app and its node_modules packages. Writes stay in
// memory in Rust (`__writeFile`): uniwind's artifact (`uniwind.css`) reaches Tailwind without a write
// to node_modules. Nothing reaches the disk.
const text = (p) => String(p)
export const readFileSync = (p) => {
    const content = __readFile(text(p))
    if (content === null || content === undefined) throw Object.assign(new Error(`ENOENT: ${p}`), { code: 'ENOENT' })
    return content
}
export const existsSync = (p) => {
    const content = __readFile(text(p))
    return content !== null && content !== undefined
}
export const writeFileSync = (p, content) => void __writeFile(text(p), String(content))
export const renameSync = (from, to) => void __renameFile(text(from), text(to))
export const rmSync = (p) => void __removeFile(text(p))
export const mkdirSync = () => {}
export const promises = { readFile: async (p) => readFileSync(p) }
export default { readFileSync, existsSync, writeFileSync, renameSync, rmSync, mkdirSync, promises }
