// Read-only `fs` for QuickJS, backed by Rust. Writes do nothing: the probe does not generate artifacts.
export const readFileSync = (p) => {
    const content = __readFile(String(p))
    if (content === null) throw new Error(`ENOENT: ${p}`)
    return content
}
export const existsSync = (p) => __readFile(String(p)) !== null
export const realpathSync = (p) => p
export const promises = { readFile: async (p) => readFileSync(p) }
const nothing = () => {}
export const writeFileSync = nothing
export const renameSync = nothing
export const rmSync = nothing
export const mkdirSync = nothing
export default { readFileSync, existsSync, realpathSync, promises, writeFileSync, renameSync, rmSync, mkdirSync }
