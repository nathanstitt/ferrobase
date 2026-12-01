// `@tailwindcss/oxide` for QuickJS: the class-name scan runs in Rust (the `tailwind` crate's port of oxide).
export class Scanner {
    constructor({ sources }) {
        this.sources = sources
    }
    scan() {
        return JSON.parse(__scan(JSON.stringify(this.sources)))
    }
}
