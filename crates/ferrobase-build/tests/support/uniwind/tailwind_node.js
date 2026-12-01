// `@tailwindcss/node` for QuickJS: Tailwind's own compiler (`tailwindcss`), with stylesheets read
// through the `fs` shim and resolved by Rust.
import { compile as coreCompile } from 'tailwindcss'
import { readFileSync } from 'fs'

export const normalizePath = (p) => p
export const compile = async (css, { base, onDependency }) =>
    coreCompile(css, {
        base,
        loadStylesheet: async (id, from) => {
            const path = __resolveStylesheet(id, from)
            onDependency?.(path)
            return { path, base: path.slice(0, path.lastIndexOf('/')), content: readFileSync(path) }
        },
        loadModule: async (id) => {
            throw new Error(`a Tailwind plugin or config module is not supported: ${id}`)
        },
    })
