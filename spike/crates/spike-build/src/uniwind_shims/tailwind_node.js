// `@tailwindcss/node` for QuickJS: Tailwind's core compiler with stylesheet loading from Rust.
import { compile as coreCompile } from 'tailwindcss'

export const normalizePath = (p) => p
export const compile = async (css, { base }) => {
    const compiler = await coreCompile(css, {
        base,
        loadStylesheet: async (id, from) => {
            const path = __resolveStylesheet(id, from)
            const content = __readFile(path)
            if (content === null) throw new Error(`stylesheet not found: ${id} (from ${from})`)
            return { path, base: path.slice(0, path.lastIndexOf('/')), content }
        },
        loadModule: async (id) => {
            throw new Error(`loadModule is not supported in the probe: ${id}`)
        },
    })
    return { sources: compiler.sources ?? [], build: (candidates) => compiler.build(candidates) }
}
