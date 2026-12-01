// `@tailwindcss/node` for QuickJS. uniwind's theme scan calls `compile` only to learn which stylesheets
// the `@import`s of the CSS entry load (`onDependency`); Rust compiles with the `tailwind` crate and
// gives the list. uniwind's build code never calls `build` on this path.
export const normalizePath = (p) => p
export const compile = async (css, { base, onDependency }) => {
    for (const file of JSON.parse(__tailwindDependencies(String(css), String(base)))) onDependency?.(file)
    return {
        sources: [],
        root: null,
        build: () => {
            throw new Error('build() is not available in the uniwind theme scan')
        },
    }
}
